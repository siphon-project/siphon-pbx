//! Outbound email: the SMTP server mail leaves through, and sending a message through it.
//!
//! **Where mail leaves.** The operator may set an instance default, so mail works before any organisation
//! configures anything, and an organisation may set its own server to override it — typically its own
//! sender domain, so the SPF and DKIM of that domain hold. [`resolve`] picks the organisation's if it has
//! one and the instance default otherwise. Neither is [`MailError::NotConfigured`], which the sender is
//! told about: a message is never dropped in silence because nobody set up a server.
//!
//! **The password** is sealed under the master key ([`crate::seal`]) with the table, the column and the
//! row's id bound to it, and is write-only: it goes in a body and never comes back out in one. A server as
//! read back says only whether it has one.
//!
//! **Protection on the wire is enforced, not advised**, since a password, a voicemail or an invite link in
//! clear text would be worse than no mail at all:
//!
//!   * `starttls` *requires* the upgrade. A server that does not offer STARTTLS, or a network in between
//!     that strips the offer, fails the send before a password or a message is written. It is never the
//!     opportunistic kind that falls back to clear text;
//!   * `tls` is TLS from the first byte (implicit TLS, usually port 465);
//!   * `plain` is allowed only to a loopback address written out, which is a relay running beside the PBX.
//!
//! Certificates are verified against the Mozilla root set built in, over the same rustls and ring the rest
//! of the binary uses. There is no setting to skip verification: a relay with a private certificate is
//! reached over loopback instead.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;
use std::time::{Duration, SystemTime};

use lettre::message::header::ContentType;
use lettre::message::{Attachment as MimeAttachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{CertificateStore, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::branding;
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, is_unique_violation};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::{TenantId, password};

/// Where a server's password is sealed: the table and column, with the row's id as the row.
const SEALED_TABLE: &str = "mail_transports";
const SEALED_COLUMN: &str = "password";
/// The longest host accepted, matching the column: the longest a DNS name can be.
const MAX_HOST: usize = 253;
/// The longest user name accepted, matching the column.
const MAX_USERNAME: usize = 256;
/// The longest password accepted, in characters.
const MAX_PASSWORD_CHARS: usize = 512;
/// The longest sender address accepted, matching the column (RFC 5321 section 4.5.3.1.3).
const MAX_ADDRESS: usize = 254;
/// The longest sender name accepted, matching the column.
const MAX_NAME: usize = 128;
/// The longest subject accepted, in characters. A subject is a line, not a document.
const MAX_SUBJECT_CHARS: usize = 250;
/// The largest attachment accepted. Most providers refuse a message much over 25 MB, and base64 grows an
/// attachment by a third on the way, so this leaves room under that for the text beside it.
pub const MAX_ATTACHMENT_BYTES: usize = 18 * 1024 * 1024;
/// How long each step with the server may take, connecting included. A server that does not answer is
/// reported as that rather than holding the request that is waiting on it.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a whole send may take, however many steps it has.
const SEND_DEADLINE: Duration = Duration::from_secs(60);

/// How the connection to the server is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// Connect in clear text and require STARTTLS before anything else is said (usually port 587).
    Starttls,
    /// TLS from the first byte (usually port 465).
    Tls,
    /// No protection at all: only to a loopback address written out.
    Plain,
}

impl Security {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starttls => "starttls",
            Self::Tls => "tls",
            Self::Plain => "plain",
        }
    }

    fn from_stored(text: &str) -> Result<Self> {
        match text {
            "starttls" => Ok(Self::Starttls),
            "tls" => Ok(Self::Tls),
            "plain" => Ok(Self::Plain),
            other => Err(Error::Corrupt {
                what: "mail server",
                reason: format!("{other} is not a kind of connection security"),
            }),
        }
    }
}

/// A server's password as submitted or opened. Never shown: its `Debug` says nothing of it, and it
/// cannot be serialized.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Password(..)")
    }
}

/// Which server a scope's settings are: the instance default, or one organisation's own.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    Instance,
    Organisation(&'a TenantId),
}

impl<'a> Scope<'a> {
    fn tenant(self) -> Option<&'a TenantId> {
        match self {
            Self::Instance => None,
            Self::Organisation(tenant) => Some(tenant),
        }
    }
}

/// A server as configured.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransportSettings {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// None, or an empty one, means the server takes mail without signing in.
    #[serde(default)]
    pub username: Option<String>,
    /// Write-only. On a change, none (or an empty one) keeps the stored password for the user name.
    #[serde(default)]
    pub password: Option<Password>,
    /// The address mail is sent from, and the envelope sender.
    pub from_address: String,
    /// The name shown beside it.
    #[serde(default)]
    pub from_name: Option<String>,
}

/// A server as read back: whether it has a password, never the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MailTransport {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub username: Option<String>,
    pub has_password: bool,
    pub from_address: String,
    pub from_name: Option<String>,
    pub updated_at: jiff::Timestamp,
}

/// The instance default as an organisation sees it: where its mail would leave through, and from whom.
/// Who the operator signs in to it as is not the organisation's business.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceDefault {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub from_address: String,
    pub from_name: Option<String>,
}

/// Which server an organisation's mail leaves through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Its own.
    Organisation,
    /// The operator's instance default.
    Instance,
}

/// An organisation's mail settings: its own server if it has one, the instance default, and which of the
/// two its mail leaves through — none when neither is set, and then nothing is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationMail {
    pub own: Option<MailTransport>,
    pub instance_default: Option<InstanceDefault>,
    pub leaves_through: Option<Source>,
}

/// Why a message was not sent.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    /// Neither the organisation nor the instance has a server set up.
    #[error(
        "no mail server is set up: neither this organisation nor the instance has one, so nothing can be sent"
    )]
    NotConfigured,
    /// The message itself is wrong: an address that is not one, an attachment too large.
    #[error("{0}")]
    Message(String),
    /// The server refused it, or could not be reached or spoken to. The text is what went wrong, the
    /// server's own reply included, which is what an administrator fixes their settings from.
    #[error("the mail server at {server} did not take the message: {reason}")]
    Delivery { server: String, reason: String },
    /// The server did not finish in time.
    #[error("the mail server at {server} did not answer within {seconds} seconds")]
    TimedOut { server: String, seconds: u64 },
    /// The settings could not be read.
    #[error(transparent)]
    Store(#[from] Error),
}

/// A server resolved for sending, its password opened. Its `Debug` is safe: [`Password`]'s shows nothing.
#[derive(Debug, Clone)]
pub struct Transport {
    source: Source,
    host: String,
    port: u16,
    security: Security,
    credentials: Option<(String, Password)>,
    from: Mailbox,
}

impl Transport {
    /// Which server this is.
    pub fn source(&self) -> Source {
        self.source
    }

    /// `host:port`, as a log line and an administrator name it.
    pub fn server(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The address mail is sent from.
    pub fn from_address(&self) -> String {
        self.from.email.to_string()
    }
}

/// A file attached to a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    /// The name it is offered under. No path: separators and control characters are refused.
    pub filename: String,
    /// Its media type, such as `audio/wav`.
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// A message to send: one recipient, a subject, a plain-text body and at most one attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub to: String,
    pub subject: String,
    pub text: String,
    pub attachment: Option<Attachment>,
}

/// The message a "send a test" action sends: nothing in it but what says it is a test, so what the action
/// can put into somebody's inbox is fixed. It names the product as `product_name`, the deployment's brand.
pub fn test_message(to: &str, transport: &Transport, product_name: &str) -> Message {
    let through = match transport.source {
        Source::Organisation => "this organisation's own mail server",
        Source::Instance => "the instance's default mail server",
    };
    // A brand's name is checked when it is saved; this keeps a subject one line whatever it holds.
    let product = one_line(product_name, branding::MAX_PRODUCT_NAME_CHARS);
    Message {
        to: to.to_owned(),
        subject: format!("Test message from {product}"),
        text: format!(
            "This is a test message from {product}.\r\n\r\nIt left through {through}, {}, as {}. If it arrived, mail from this PBX will arrive too.\r\n",
            transport.server(),
            transport.from_address()
        ),
        attachment: None,
    }
}

/// Text somebody else chose (a caller's display name, a person's or an organisation's name) as it may go
/// in a subject or on a line of a body: every control character becomes a space, so it cannot start a
/// header of its own, runs of white space become one, and it is cut at `most_chars`.
pub(crate) fn one_line(text: &str, most_chars: usize) -> String {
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
        .take(most_chars)
        .collect()
}

/// A moment as a message says it: on the clock of `time_zone`, with the zone named, or in UTC when the
/// zone is not one.
pub(crate) fn on_the_clock(instant: jiff::Timestamp, time_zone: &str) -> String {
    match jiff::tz::TimeZone::get(time_zone) {
        Ok(zone) => format!(
            "{} ({time_zone})",
            instant.to_zoned(zone).strftime("%Y-%m-%d %H:%M")
        ),
        Err(_) => format!("{} (UTC)", instant.strftime("%Y-%m-%d %H:%M")),
    }
}

// ── checking settings ────────────────────────────────────────────────────────────────────────────────

/// Whether `host` is a loopback address written out. A name is not one, however it usually resolves.
fn is_loopback(host: &str) -> bool {
    host.parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// A host as stored: an IP address, brackets dropped, or a DNS name in lower case.
fn checked_host(text: &str) -> Result<String> {
    let trimmed = text.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|inside| inside.strip_suffix(']'))
        .unwrap_or(trimmed);
    if let Ok(address) = unbracketed.parse::<IpAddr>() {
        return Ok(address.to_string());
    }
    let refused = || {
        Error::Invalid(format!(
            "{trimmed:?} is not a mail server's address: give a host name such as smtp.example.com, or an IP address"
        ))
    };
    if trimmed.is_empty() || trimmed.len() > MAX_HOST {
        return Err(refused());
    }
    let name = trimmed.trim_end_matches('.').to_ascii_lowercase();
    let label_is_valid = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };
    if name.split('.').all(label_is_valid) {
        Ok(name)
    } else {
        Err(refused())
    }
}

/// A user name as submitted; none if empty.
fn checked_username(text: Option<&str>) -> Result<Option<String>> {
    let Some(trimmed) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_USERNAME {
        return Err(Error::Invalid(format!(
            "a mail server user name may have at most {MAX_USERNAME} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "a mail server user name cannot hold line breaks or control characters".to_owned(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// A password as submitted; none if empty. No message ever names it.
///
/// Not trimmed: a password may begin or end with a space, and changing what was typed would lock the
/// administrator out with no way to see why. A line break is refused instead, which is what a paste with
/// a stray newline on it looks like.
fn checked_password(password: Option<&Password>) -> Result<Option<Password>> {
    let Some(password) = password.filter(|password| !password.0.is_empty()) else {
        return Ok(None);
    };
    if password.0.chars().count() > MAX_PASSWORD_CHARS {
        return Err(Error::Invalid(format!(
            "a mail server password may have at most {MAX_PASSWORD_CHARS} characters"
        )));
    }
    if password.0.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "a mail server password cannot hold line breaks or control characters; check what was pasted"
                .to_owned(),
        ));
    }
    Ok(Some(password.clone()))
}

/// An email address, or why it is not one.
fn checked_address(what: &str, text: &str) -> std::result::Result<Address, String> {
    let trimmed = text.trim();
    if trimmed.len() > MAX_ADDRESS {
        return Err(format!("{what} may have at most {MAX_ADDRESS} characters"));
    }
    Address::from_str(trimmed).map_err(|_| {
        format!("{trimmed:?} is not an email address: give one such as someone@example.com")
    })
}

/// A sender name; none if empty.
fn checked_name(text: Option<&str>) -> Result<Option<String>> {
    let Some(trimmed) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_NAME {
        return Err(Error::Invalid(format!(
            "a sender name may have at most {MAX_NAME} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "a sender name cannot hold line breaks or control characters".to_owned(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Settings that passed every check. Its `Debug` is safe.
#[derive(Debug)]
struct Checked {
    host: String,
    port: u16,
    security: Security,
    username: Option<String>,
    password: Option<Password>,
    from_address: String,
    from_name: Option<String>,
}

/// Check every setting on its own, then that they fit together.
fn checked(settings: &TransportSettings) -> Result<Checked> {
    let host = checked_host(&settings.host)?;
    if settings.port == 0 {
        return Err(Error::Invalid(
            "a mail server's port is between 1 and 65535; submission is usually 587 with STARTTLS or 465 with TLS"
                .to_owned(),
        ));
    }
    if settings.security == Security::Plain && !is_loopback(&host) {
        return Err(Error::Invalid(format!(
            "{host} is not a loopback address, so a connection without protection would carry the password and every message across the network in clear text: use STARTTLS or TLS, or run a relay on this machine and reach it over 127.0.0.1"
        )));
    }
    let username = checked_username(settings.username.as_deref())?;
    let password = checked_password(settings.password.as_ref())?;
    if username.is_none() && password.is_some() {
        return Err(Error::Invalid(
            "a password needs the user name it belongs to".to_owned(),
        ));
    }
    let from_address = checked_address("a sender address", &settings.from_address)
        .map_err(Error::Invalid)?
        .to_string();
    let from_name = checked_name(settings.from_name.as_deref())?;
    Ok(Checked {
        host,
        port: settings.port,
        security: settings.security,
        username,
        password,
        from_address,
        from_name,
    })
}

// ── storing settings ─────────────────────────────────────────────────────────────────────────────────

/// The key a password is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a mail server password cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn seal_password(key: &MasterKey, id: &str, password: &Password) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id),
        password.0.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

fn open_password(key: Option<&MasterKey>, id: &str, sealed: &[u8]) -> Result<Password> {
    let opened = seal::open(
        sealing_key(key)?,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id),
        sealed,
    )
    .map_err(|error| Error::Corrupt {
        what: "mail server password",
        reason: format!("it will not open: {error}"),
    })?;
    String::from_utf8(opened)
        .map(Password)
        .map_err(|_| Error::Corrupt {
            what: "mail server password",
            reason: "it is not text".to_owned(),
        })
}

/// The condition a scope's row is found by: `$1` is the organisation, null for the instance default.
const SCOPE: &str = "tenant_id IS NOT DISTINCT FROM $1::text::uuid";

/// Every column a [`MailTransport`] is read from. The password itself is never selected.
const COLUMNS: &str =
    "host, port, security, username, password IS NOT NULL, from_address, from_name, updated_at";

fn from_row(row: &Row) -> Result<MailTransport> {
    let port: i32 = row.get(1);
    Ok(MailTransport {
        host: row.get(0),
        port: u16::try_from(port).map_err(|_| Error::Corrupt {
            what: "mail server",
            reason: format!("{port} is not a port"),
        })?,
        security: Security::from_stored(row.get(2))?,
        username: row.get(3),
        has_password: row.get(4),
        from_address: row.get(5),
        from_name: row.get(6),
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(7))?,
    })
}

async fn fetch(client: &impl GenericClient, scope: Scope<'_>) -> Result<Option<MailTransport>> {
    let tenant = scope.tenant().map(TenantId::as_str);
    client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM mail_transports WHERE {SCOPE}"),
            &[&tenant],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// The server a scope has set, or `None` while it has none.
pub async fn get(database: &Database, scope: Scope<'_>) -> Result<Option<MailTransport>> {
    let connection = database.get().await?;
    fetch(&*connection, scope).await
}

/// An organisation's own server, the instance default, and which its mail leaves through.
pub async fn for_organisation(database: &Database, tenant: &TenantId) -> Result<OrganisationMail> {
    let connection = database.get().await?;
    let own = fetch(&*connection, Scope::Organisation(tenant)).await?;
    let instance_default = fetch(&*connection, Scope::Instance)
        .await?
        .map(|transport| InstanceDefault {
            host: transport.host,
            port: transport.port,
            security: transport.security,
            from_address: transport.from_address,
            from_name: transport.from_name,
        });
    let leaves_through = match (&own, &instance_default) {
        (Some(_), _) => Some(Source::Organisation),
        (None, Some(_)) => Some(Source::Instance),
        (None, None) => None,
    };
    Ok(OrganisationMail {
        own,
        instance_default,
        leaves_through,
    })
}

/// What an audit entry names a server by: where mail goes, never who signs in to it.
fn subject(transport: &MailTransport) -> String {
    format!("{}:{}", transport.host, transport.port)
}

/// Set a scope's server, or change it. Given no password it keeps the one stored, as long as the user
/// name still has one; clearing the user name clears the password with it.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    scope: Scope<'_>,
    key: Option<&MasterKey>,
    settings: &TransportSettings,
) -> Result<MailTransport> {
    let checked = checked(settings)?;
    let tenant = scope.tenant().map(TenantId::as_str);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored: Option<(String, bool)> = transaction
        .query_opt(
            &format!(
                "SELECT id::text, password IS NOT NULL FROM mail_transports WHERE {SCOPE} FOR UPDATE"
            ),
            &[&tenant],
        )
        .await?
        .map(|row| (row.get(0), row.get(1)));
    // The id comes first: the password is sealed to the row it is stored in.
    let id = match &stored {
        Some((id, _)) => id.clone(),
        None => transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get(0),
    };
    let has_password = stored.as_ref().is_some_and(|(_, has)| *has);
    // An organisation's server holding a password is the organisation's alone to change: its host, port
    // and protection decide where that password is sent next. The instance default is the operator's own.
    if let Scope::Organisation(_) = scope {
        by.may_change_what_holds_a_secret("the mail server", has_password)?;
    }
    // Whether the stored password stays, and what replaces it otherwise.
    let (keep, sealed) = match (&checked.username, &checked.password, has_password) {
        (Some(_), Some(password), _) => (
            false,
            Some(seal_password(sealing_key(key)?, &id, password)?),
        ),
        (Some(_), None, true) => (true, None),
        (Some(_), None, false) => {
            return Err(Error::Invalid(
                "a user name needs its password: give the password the mail server signs this user in with"
                    .to_owned(),
            ));
        }
        (None, _, _) => (false, None),
    };
    let port = i32::from(checked.port);
    let written = if stored.is_some() {
        transaction
            .execute(
                "UPDATE mail_transports SET host = $2, port = $3, security = $4, username = $5,
                     password = CASE WHEN $6::boolean THEN password ELSE $7::bytea END,
                     from_address = $8, from_name = $9, updated_at = now()
                 WHERE id = $1::text::uuid",
                &[
                    &id,
                    &checked.host,
                    &port,
                    &checked.security.as_str(),
                    &checked.username,
                    &keep,
                    &sealed,
                    &checked.from_address,
                    &checked.from_name,
                ],
            )
            .await
    } else {
        transaction
            .execute(
                "INSERT INTO mail_transports
                     (id, tenant_id, host, port, security, username, password, from_address, from_name)
                 VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6, $7, $8, $9)",
                &[
                    &id,
                    &tenant,
                    &checked.host,
                    &port,
                    &checked.security.as_str(),
                    &checked.username,
                    &sealed,
                    &checked.from_address,
                    &checked.from_name,
                ],
            )
            .await
    };
    written.map_err(|error| {
        if is_unique_violation(&error) {
            Error::Conflict(
                "the mail server was set up at the same moment by someone else; load it again and retry"
                    .to_owned(),
            )
        } else {
            Error::Database(error)
        }
    })?;
    let transport = fetch(&transaction, scope)
        .await?
        .ok_or(Error::NotFound("mail server"))?;
    audit::record(
        &transaction,
        scope.tenant(),
        by,
        "mail_server.set",
        &subject(&transport),
    )
    .await?;
    transaction.commit().await?;
    Ok(transport)
}

/// Remove a scope's server and its password. An organisation's mail then leaves through the instance
/// default, if there is one.
pub async fn delete(database: &Database, by: Actor<'_>, scope: Scope<'_>) -> Result<()> {
    let tenant = scope.tenant().map(TenantId::as_str);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!("DELETE FROM mail_transports WHERE {SCOPE} RETURNING host, port"),
            &[&tenant],
        )
        .await?
        .ok_or(Error::NotFound("mail server"))?;
    let removed = format!("{}:{}", row.get::<_, String>(0), row.get::<_, i32>(1));
    audit::record(
        &transaction,
        scope.tenant(),
        by,
        "mail_server.removed",
        &removed,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// The server mail for `tenant` leaves through, its password opened: the organisation's own if it has
/// one, the instance default otherwise. With no organisation (mail an operator's action sends), the
/// instance default only.
pub async fn resolve(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: Option<&TenantId>,
) -> std::result::Result<Transport, MailError> {
    let connection = database.get().await?;
    // The organisation's own row sorts first; the instance default is the only row with no organisation.
    let row = connection
        .query_opt(
            "SELECT id::text, tenant_id IS NOT NULL, host, port, security, username, password,
                    from_address, from_name
             FROM mail_transports
             WHERE tenant_id IS NULL OR tenant_id = $1::text::uuid
             ORDER BY tenant_id IS NULL
             LIMIT 1",
            &[&tenant.map(TenantId::as_str)],
        )
        .await
        .map_err(Error::from)?
        .ok_or(MailError::NotConfigured)?;
    let id: String = row.get(0);
    let source = if row.get::<_, bool>(1) {
        Source::Organisation
    } else {
        Source::Instance
    };
    let port: i32 = row.get(3);
    let credentials = match (
        row.get::<_, Option<String>>(5),
        row.get::<_, Option<Vec<u8>>>(6),
    ) {
        (Some(username), Some(sealed)) => Some((username, open_password(key, &id, &sealed)?)),
        _ => None,
    };
    let from_address: String = row.get(7);
    let from = Mailbox::new(
        row.get(8),
        checked_address("a sender address", &from_address).map_err(|reason| Error::Corrupt {
            what: "mail server",
            reason,
        })?,
    );
    Ok(Transport {
        source,
        host: row.get(2),
        port: u16::try_from(port).map_err(|_| Error::Corrupt {
            what: "mail server",
            reason: format!("{port} is not a port"),
        })?,
        security: Security::from_stored(row.get(4))?,
        credentials,
        from,
    })
}

// ── sending ──────────────────────────────────────────────────────────────────────────────────────────

/// The message as the mail library builds it, or why it cannot be one.
fn built(
    transport: &Transport,
    message: &Message,
) -> std::result::Result<lettre::Message, MailError> {
    let to = checked_address("a recipient address", &message.to).map_err(MailError::Message)?;
    let subject = message.subject.trim();
    if subject.chars().count() > MAX_SUBJECT_CHARS || subject.chars().any(char::is_control) {
        return Err(MailError::Message(format!(
            "a subject is one line of at most {MAX_SUBJECT_CHARS} characters"
        )));
    }
    // The Message-ID names the sender's own domain rather than this machine's name, which says nothing
    // outside it (RFC 5322 section 3.6.4).
    let unique = password::random_hex(16)?;
    let builder = lettre::Message::builder()
        .from(transport.from.clone())
        .to(Mailbox::new(None, to))
        .subject(subject)
        .message_id(Some(format!(
            "<{unique}@{}>",
            transport.from.email.domain()
        )));
    let text = SinglePart::plain(message.text.clone());
    let built = match &message.attachment {
        None => builder.singlepart(text),
        Some(attachment) => {
            if attachment.bytes.len() > MAX_ATTACHMENT_BYTES {
                return Err(MailError::Message(format!(
                    "an attachment may be at most {} MB",
                    MAX_ATTACHMENT_BYTES / (1024 * 1024)
                )));
            }
            let filename = attachment.filename.trim();
            if filename.is_empty()
                || filename.contains(['/', '\\'])
                || filename.chars().any(char::is_control)
            {
                return Err(MailError::Message(format!(
                    "{filename:?} is not an attachment's name: give a file name with no path in it"
                )));
            }
            let content_type = ContentType::parse(&attachment.content_type).map_err(|_| {
                MailError::Message(format!(
                    "{:?} is not a media type such as audio/wav",
                    attachment.content_type
                ))
            })?;
            let part = MimeAttachment::new(filename.to_owned())
                .body(attachment.bytes.clone(), content_type);
            builder.multipart(MultiPart::mixed().singlepart(text).singlepart(part))
        }
    };
    built.map_err(|error| MailError::Message(format!("the message cannot be built: {error}")))
}

/// The mail library's connection to the server, as `transport` says to make it.
fn connection(
    transport: &Transport,
) -> std::result::Result<AsyncSmtpTransport<Tokio1Executor>, MailError> {
    let tls = |host: &str| {
        TlsParameters::builder(host.to_owned())
            .certificate_store(CertificateStore::WebpkiRoots)
            .build_rustls()
            .map_err(|error| MailError::Delivery {
                server: transport.server(),
                reason: format!("TLS could not be set up: {error}"),
            })
    };
    let protection = match transport.security {
        // Required, never Opportunistic: a server or a network in between that does not offer STARTTLS
        // fails the send before the password or the message is written.
        Security::Starttls => Tls::Required(tls(&transport.host)?),
        Security::Tls => Tls::Wrapper(tls(&transport.host)?),
        Security::Plain => Tls::None,
    };
    // EHLO names the sender's domain: this machine's own name means nothing outside it, and a bare
    // "localhost" is what a server checking the greeting refuses (RFC 5321 section 4.1.4).
    let hello = ClientId::Domain(transport.from.email.domain().to_owned());
    let mut builder =
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(transport.host.clone())
            .port(transport.port)
            .tls(protection)
            .hello_name(hello)
            .timeout(Some(COMMAND_TIMEOUT));
    if let Some((username, password)) = &transport.credentials {
        builder = builder
            .credentials(Credentials::new(username.clone(), password.0.clone()))
            .authentication(vec![Mechanism::Plain, Mechanism::Login]);
    }
    Ok(builder.build())
}

/// Send `message` through `transport`.
///
/// A failure is logged here with where it was going and why, never with the password, and returned with
/// the server's own words in it so the administrator can act on them.
pub async fn send(transport: &Transport, message: &Message) -> std::result::Result<(), MailError> {
    send_within(transport, message, SEND_DEADLINE).await
}

/// [`send`], bounded by `deadline` as a whole: for a message somebody is waiting on, such as an invite
/// sent while the request that made it is still open.
pub async fn send_within(
    transport: &Transport,
    message: &Message,
    deadline: Duration,
) -> std::result::Result<(), MailError> {
    let email = built(transport, message)?;
    let smtp = connection(transport)?;
    let server = transport.server();
    match tokio::time::timeout(deadline, smtp.send(email)).await {
        Ok(Ok(_)) => {
            tracing::info!(
                server = %server,
                source = ?transport.source,
                has_attachment = message.attachment.is_some(),
                "a message was handed to the mail server"
            );
            Ok(())
        }
        Ok(Err(error)) => {
            let reason = describe(&error);
            tracing::warn!(
                server = %server,
                source = ?transport.source,
                security = transport.security.as_str(),
                reason = %reason,
                "the mail server did not take a message"
            );
            Err(MailError::Delivery { server, reason })
        }
        Err(_) => {
            tracing::warn!(
                server = %server,
                source = ?transport.source,
                seconds = deadline.as_secs_f64(),
                "the mail server did not finish a send in time"
            );
            Err(MailError::TimedOut {
                server,
                seconds: deadline.as_secs(),
            })
        }
    }
}

/// An SMTP failure in words an administrator can act on: the library's own description and, below it,
/// what caused it — which for a refusal is the server's reply.
fn describe(error: &lettre::transport::smtp::Error) -> String {
    let mut text = error.to_string();
    if error.is_timeout() {
        text.push_str(" (the server stopped answering)");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::smtp_sink::{self, SinkBehaviour, SmtpSink};

    fn settings(host: &str, security: Security) -> TransportSettings {
        TransportSettings {
            host: host.to_owned(),
            port: 587,
            security,
            username: None,
            password: None,
            from_address: "pbx@example.com".to_owned(),
            from_name: Some("Example Office".to_owned()),
        }
    }

    /// A transport to the sink on this machine, signing in as `user` when given.
    fn to_sink(sink: &SmtpSink, security: Security, user: Option<(&str, &str)>) -> Transport {
        Transport {
            source: Source::Organisation,
            host: "127.0.0.1".to_owned(),
            port: sink.port(),
            security,
            credentials: user.map(|(name, secret)| (name.to_owned(), Password::new(secret))),
            from: Mailbox::new(
                Some("Example Office".to_owned()),
                Address::from_str("pbx@example.com").unwrap(),
            ),
        }
    }

    /// 0.1 s of 8 kHz silence with a few bytes that are not text, so a decoder that lost or mangled any
    /// byte shows it.
    fn audio() -> Vec<u8> {
        let mut bytes = b"RIFF\x24\x06\x00\x00WAVEfmt ".to_vec();
        bytes.extend((0u8..=255).cycle().take(1600));
        bytes
    }

    #[test]
    fn plain_is_accepted_to_a_loopback_address_and_refused_to_anything_else() {
        for host in ["127.0.0.1", "127.0.0.53", "::1", "[::1]"] {
            assert!(
                checked(&settings(host, Security::Plain)).is_ok(),
                "{host} is loopback"
            );
        }
        // The positive control above is on the same check: the refusal below is the rule, not a host the
        // checker cannot read.
        for host in [
            "localhost",
            "192.0.2.10",
            "smtp.example.com",
            "::ffff:127.0.0.1",
        ] {
            let refused = checked(&settings(host, Security::Plain)).unwrap_err();
            assert!(
                matches!(&refused, Error::Invalid(reason) if reason.contains("clear text")),
                "{host}: {refused}"
            );
            assert!(
                checked(&settings(host, Security::Starttls)).is_ok(),
                "{host}"
            );
        }
    }

    #[test]
    fn a_password_needs_a_user_name_and_neither_shows_in_debug_output() {
        let mut with_password = settings("smtp.example.com", Security::Starttls);
        with_password.password = Some(Password::new("hunter2-but-longer"));
        assert!(checked(&with_password).is_err());
        with_password.username = Some("pbx".to_owned());
        let accepted = checked(&with_password).unwrap();
        assert!(!format!("{accepted:?}").contains("hunter2"));
        assert!(!format!("{with_password:?}").contains("hunter2"));
        let mut broken = with_password.clone();
        broken.password = Some(Password::new("pasted\n"));
        assert!(checked(&broken).is_err());
    }

    #[test]
    fn hosts_and_addresses_are_checked() {
        assert_eq!(
            checked_host(" SMTP.Example.com. ").unwrap(),
            "smtp.example.com"
        );
        assert_eq!(checked_host("[2001:db8::1]").unwrap(), "2001:db8::1");
        for bad in [
            "",
            "smtp example.com",
            "smtp.example.com:587",
            "-a.example.com",
            "a..b",
        ] {
            assert!(checked_host(bad).is_err(), "{bad:?}");
        }
        let mut bad_from = settings("smtp.example.com", Security::Tls);
        bad_from.from_address = "not an address".to_owned();
        assert!(checked(&bad_from).is_err());
        let mut zero = settings("smtp.example.com", Security::Tls);
        zero.port = 0;
        assert!(checked(&zero).is_err());
    }

    #[tokio::test]
    async fn a_message_with_an_attachment_reaches_the_server_as_it_was_sent() {
        let sink = SmtpSink::start(SinkBehaviour::default()).await;
        let transport = to_sink(&sink, Security::Plain, Some(("pbx-user", "s3cret pass")));
        let message = Message {
            to: "someone@example.com".to_owned(),
            subject: "Voicemail from +15550142".to_owned(),
            text: "A caller left you a message.\r\n.A line that begins with a dot.\r\n".to_owned(),
            attachment: Some(Attachment {
                filename: "message.wav".to_owned(),
                content_type: "audio/wav".to_owned(),
                bytes: audio(),
            }),
        };
        send(&transport, &message).await.unwrap();

        let deliveries = sink.deliveries();
        assert_eq!(deliveries.len(), 1);
        let delivery = &deliveries[0];
        // The envelope, and the credentials as AUTH PLAIN carried them.
        assert_eq!(delivery.hello, "example.com");
        assert_eq!(delivery.mail_from, "pbx@example.com");
        assert_eq!(delivery.recipients, vec!["someone@example.com".to_owned()]);
        assert_eq!(
            delivery.authenticated,
            Some(("pbx-user".to_owned(), "s3cret pass".to_owned()))
        );
        // The headers.
        assert_eq!(
            smtp_sink::header(&delivery.data, "Subject").as_deref(),
            Some("Voicemail from +15550142")
        );
        assert_eq!(
            smtp_sink::header(&delivery.data, "From").as_deref(),
            Some("\"Example Office\" <pbx@example.com>")
        );
        assert_eq!(
            smtp_sink::header(&delivery.data, "To").as_deref(),
            Some("someone@example.com")
        );
        let message_id = smtp_sink::header(&delivery.data, "Message-ID").unwrap();
        assert!(message_id.ends_with("@example.com>"), "{message_id}");
        assert!(smtp_sink::header(&delivery.data, "Date").is_some());
        // The text, and the attachment byte for byte.
        let parts = smtp_sink::parts(&delivery.data).unwrap();
        assert_eq!(
            parts.len(),
            2,
            "{:?}",
            String::from_utf8_lossy(&delivery.data)
        );
        assert!(
            parts[0]
                .header("Content-Type")
                .unwrap()
                .starts_with("text/plain")
        );
        assert_eq!(
            String::from_utf8_lossy(&parts[0].body),
            "A caller left you a message.\r\n.A line that begins with a dot.\r\n"
        );
        let disposition = parts[1].header("Content-Disposition").unwrap();
        assert!(disposition.starts_with("attachment"), "{disposition}");
        assert!(disposition.contains("message.wav"), "{disposition}");
        assert_eq!(
            parts[1].header("Content-Type").as_deref(),
            Some("audio/wav")
        );
        assert_eq!(parts[1].body, audio());
    }

    #[test]
    fn the_test_message_names_the_product_it_is_given_and_no_other() {
        let transport = Transport {
            source: Source::Instance,
            host: "127.0.0.1".to_owned(),
            port: 25,
            security: Security::Plain,
            credentials: None,
            from: Mailbox::new(None, Address::from_str("pbx@example.com").unwrap()),
        };
        let branded = test_message("someone@example.com", &transport, "Example Voice");
        assert_eq!(branded.subject, "Test message from Example Voice");
        assert!(
            branded
                .text
                .starts_with("This is a test message from Example Voice."),
            "{}",
            branded.text
        );
        for text in [&branded.subject, &branded.text] {
            assert!(!text.to_lowercase().contains("siphon"), "{text}");
        }
        // The stock brand, as a deployment nobody branded sends it.
        let stock = test_message(
            "someone@example.com",
            &transport,
            branding::DEFAULT_PRODUCT_NAME,
        );
        assert_eq!(
            stock.subject,
            format!("Test message from {}", branding::DEFAULT_PRODUCT_NAME)
        );
        // A name that somehow held a line break still makes a one-line subject.
        let broken = test_message("someone@example.com", &transport, "Example\r\nBcc: x");
        assert_eq!(broken.subject, "Test message from Example Bcc: x");
    }

    #[tokio::test]
    async fn a_message_without_credentials_is_sent_without_signing_in() {
        let sink = SmtpSink::start(SinkBehaviour::default()).await;
        let transport = to_sink(&sink, Security::Plain, None);
        let message = test_message(
            "someone@example.com",
            &transport,
            branding::DEFAULT_PRODUCT_NAME,
        );
        send(&transport, &message).await.unwrap();
        let delivery = &sink.deliveries()[0];
        assert_eq!(delivery.authenticated, None);
        assert_eq!(smtp_sink::parts(&delivery.data).unwrap().len(), 1);
        assert!(
            sink.sessions()[0]
                .iter()
                .all(|command| !command.to_ascii_uppercase().starts_with("AUTH"))
        );
    }

    #[tokio::test]
    async fn a_refused_sign_in_is_reported_in_the_servers_own_words() {
        let sink = SmtpSink::start(SinkBehaviour {
            refuse_authentication: true,
            ..SinkBehaviour::default()
        })
        .await;
        let transport = to_sink(&sink, Security::Plain, Some(("pbx-user", "wrong")));
        let error = send(
            &transport,
            &test_message(
                "someone@example.com",
                &transport,
                branding::DEFAULT_PRODUCT_NAME,
            ),
        )
        .await
        .unwrap_err();
        let text = error.to_string();
        assert!(matches!(error, MailError::Delivery { .. }), "{text}");
        assert!(text.contains("535"), "{text}");
        assert!(
            text.contains("Authentication credentials invalid"),
            "{text}"
        );
        assert!(!text.contains("wrong"), "{text}");
        assert!(sink.deliveries().is_empty());
    }

    #[tokio::test]
    async fn starttls_is_required_so_a_server_that_does_not_offer_it_gets_no_password_and_no_message()
     {
        // The sink offers AUTH and no STARTTLS, which is what a network stripping the offer looks like.
        let sink = SmtpSink::start(SinkBehaviour::default()).await;
        let transport = to_sink(&sink, Security::Starttls, Some(("pbx-user", "s3cret")));
        let error = send(
            &transport,
            &test_message(
                "someone@example.com",
                &transport,
                branding::DEFAULT_PRODUCT_NAME,
            ),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, MailError::Delivery { .. }), "{error}");
        let sessions = sink.sessions();
        assert!(!sessions.is_empty(), "the sink was never reached");
        for command in sessions.iter().flatten() {
            let upper = command.to_ascii_uppercase();
            assert!(
                !upper.starts_with("AUTH")
                    && !upper.starts_with("MAIL")
                    && !upper.starts_with("DATA"),
                "{command}"
            );
        }
        assert!(sink.deliveries().is_empty());
        // The same sink takes the same message when the connection is set up to be plain, so the refusal
        // above is the STARTTLS rule and not a sink that takes nothing.
        let plain = to_sink(&sink, Security::Plain, Some(("pbx-user", "s3cret")));
        send(
            &plain,
            &test_message(
                "someone@example.com",
                &plain,
                branding::DEFAULT_PRODUCT_NAME,
            ),
        )
        .await
        .unwrap();
        assert_eq!(sink.deliveries().len(), 1);
    }

    #[tokio::test]
    async fn a_server_that_stops_answering_is_reported_rather_than_waited_on() {
        let sink = SmtpSink::start(SinkBehaviour {
            silent: true,
            ..SinkBehaviour::default()
        })
        .await;
        let transport = to_sink(&sink, Security::Plain, None);
        let error = send_within(
            &transport,
            &test_message(
                "someone@example.com",
                &transport,
                branding::DEFAULT_PRODUCT_NAME,
            ),
            Duration::from_millis(300),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, MailError::TimedOut { .. }), "{error}");
        assert_eq!(sink.sessions().len(), 1, "the sink was never reached");
    }

    #[tokio::test]
    async fn a_message_that_is_not_one_is_refused_before_anything_is_sent() {
        let sink = SmtpSink::start(SinkBehaviour::default()).await;
        let transport = to_sink(&sink, Security::Plain, None);
        let mut message =
            test_message("not an address", &transport, branding::DEFAULT_PRODUCT_NAME);
        assert!(matches!(
            send(&transport, &message).await,
            Err(MailError::Message(_))
        ));
        message.to = "someone@example.com".to_owned();
        message.attachment = Some(Attachment {
            filename: "../../etc/passwd".to_owned(),
            content_type: "text/plain".to_owned(),
            bytes: vec![1],
        });
        assert!(matches!(
            send(&transport, &message).await,
            Err(MailError::Message(_))
        ));
        assert!(sink.sessions().is_empty());
    }
}
