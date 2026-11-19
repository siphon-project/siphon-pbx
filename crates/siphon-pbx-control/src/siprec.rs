//! A recording session another PBX sends (SIPREC, RFC 7866), from siphon-sip's offer to a recorded call.
//!
//! siphon-sip offers every recording session to this app before it answers it (`srs.app`, a `StasisStart`
//! with `kind: "siprec"`). This module decides it, and for one it takes, records it and keeps it as a call of
//! its own, so it is listed, played and sent to the organisation's receiver like a call a flow recorded.
//!
//! **Decided before anything is answered.** The organisation is the one whose SIP domain the Request-URI
//! names, and the session is taken only when that organisation has SIPREC on and lists the source the
//! session came from, after the deployment's own country and network rules and the organisation's own access
//! rules ([`SiprecDecider`]). A refusal is the SIP final response siphon-sip sends: nothing is anchored.
//!
//! **Recorded into a directory of its own**, which siphon-pbx makes and names in its `accept`, as one stereo
//! Ogg Opus file for a two-party session (the participant the first `participantstreamassoc` sends on the
//! left). siphon-sip reports each file in `RecordingSessionEnded`, and a file is read only when its path is
//! directly inside that directory: a path from an event is never trusted to point anywhere else.
//!
//! **Kept from `RecordingSessionEnded` alone**, which lists every closed file with the session's final
//! metadata, so a metadata update mid-call is in the record without being tracked here. That is also what
//! lets a session survive a restart of siphon-pbx: the key, the organisation and the start are set as the
//! channel's variables before it is accepted, which `resync` hands back, and the reattached session waits
//! for the same event.

use std::net::IpAddr;
use std::path::{Component, Path};
use std::pin::Pin;
use std::sync::Arc;

use jiff::Timestamp;
use siphon_pbx_core::TenantId;
use siphon_pbx_core::access_rules::{AccessRules, Decision as AccessDecision};
use siphon_pbx_core::call_recordings::{Format, NewPart, Source};
use siphon_pbx_core::calls::SiprecCall;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::geo::{Geo, Verdict};
use siphon_pbx_core::live_calls::CallOutcome;
use siphon_pbx_core::siprec::{self as core_siprec, Decision as CoreDecision};
use tokio::sync::mpsc;

use crate::clock::Clock;
use crate::control::VerbFuture;
use crate::history::CallHistory;
use crate::incoming;
use crate::recordings::{Recordings, SIPREC_DIRECTORY_PREFIX};

/// The channel variables a taken session keeps, which `resync` hands back after a restart.
pub const VARIABLE_KEY: &str = "siphon_pbx_siprec_key";
pub const VARIABLE_TENANT: &str = "siphon_pbx_siprec_tenant";
pub const VARIABLE_STARTED_AT: &str = "siphon_pbx_siprec_started_at";

/// The response a session that could not be decided is refused with: never a 200 on a guess.
const UNDECIDED: (u16, &str) = (500, "Server Internal Error");

/// Whether a handed-over channel is a recording session.
pub fn is_offer(payload: &serde_json::Value) -> bool {
    payload.get("kind").and_then(serde_json::Value::as_str) == Some("siprec")
}

/// A recording session as siphon-sip offered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The recording dialog's Call-ID.
    pub sip_call_id: String,
    /// The Request-URI host, which names the organisation.
    pub domain: String,
    /// The recording client's own address.
    pub source: IpAddr,
}

/// Why an offer could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OfferError {
    #[error("the offer names no sip or sips Request-URI with a host")]
    NoDomain,
    #[error("the offer names no source address")]
    NoSource,
}

/// Read an offer's `StasisStart` payload.
pub fn parse_offer(sip_call_id: &str, payload: &serde_json::Value) -> Result<Offer, OfferError> {
    let domain = payload
        .get("invite")
        .and_then(|invite| invite.get("ruri"))
        .and_then(serde_json::Value::as_str)
        .and_then(incoming::uri_host)
        .ok_or(OfferError::NoDomain)?;
    let source = incoming::source_address_of(payload).ok_or(OfferError::NoSource)?;
    Ok(Offer {
        sip_call_id: sip_call_id.to_owned(),
        domain,
        source,
    })
}

/// A session this app took before siphon-pbx restarted, as its channel variables say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    pub key: String,
    pub tenant: TenantId,
    pub started_at: Timestamp,
}

impl Taken {
    /// The session a reattached channel's `resync` snapshot describes, or `None` when the channel is not one
    /// of this app's recording sessions.
    pub fn from_snapshot(payload: &serde_json::Value) -> Option<Self> {
        let vars = payload.get("vars")?;
        let read = |name: &str| vars.get(name).and_then(serde_json::Value::as_str);
        let key = read(VARIABLE_KEY).filter(|key| is_key(key))?;
        Some(Self {
            key: key.to_owned(),
            tenant: TenantId::new(read(VARIABLE_TENANT)?.to_owned()),
            started_at: read(VARIABLE_STARTED_AT)?.parse().ok()?,
        })
    }
}

/// Whether `key` is one this module makes: 32 lower-case hex digits.
fn is_key(key: &str) -> bool {
    key.len() == 32
        && key
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// What a session gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionVerdict {
    /// Record it for this organisation.
    Record { tenant: TenantId },
    /// Answer it `code` and record nothing; `why` is for the log.
    Refuse {
        code: u16,
        reason: &'static str,
        why: &'static str,
    },
}

pub type DecideFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SessionVerdict, siphon_pbx_core::Error>> + Send + 'a>>;

/// Decides a recording session.
pub trait SiprecDecider: Send + Sync + 'static {
    fn decide<'a>(&'a self, domain: &'a str, source: IpAddr) -> DecideFuture<'a>;
}

/// The decision against the database: the organisation's own SIPREC settings
/// (`siphon_pbx_core::siprec::decide`), then the deployment's country and network rules and the
/// organisation's access rules, the same two gates an ordinary call to that organisation passes.
pub struct DatabaseSiprecDecider {
    database: Database,
    geo: Arc<Geo>,
    access_rules: Arc<AccessRules>,
}

impl DatabaseSiprecDecider {
    pub fn new(database: Database, geo: Arc<Geo>, access_rules: Arc<AccessRules>) -> Self {
        Self {
            database,
            geo,
            access_rules,
        }
    }
}

impl SiprecDecider for DatabaseSiprecDecider {
    fn decide<'a>(&'a self, domain: &'a str, source: IpAddr) -> DecideFuture<'a> {
        Box::pin(async move {
            let tenant = match core_siprec::decide(&self.database, domain, source).await? {
                CoreDecision::Accept { tenant } => tenant,
                CoreDecision::Refuse { code, reason } => {
                    return Ok(SessionVerdict::Refuse {
                        code,
                        reason: reason.reason(),
                        why: reason.describe(),
                    });
                }
            };
            let geo = self.geo.decide(&self.database, Some(source)).await?;
            if let Verdict::Refused(_) = geo.verdict {
                return Ok(SessionVerdict::Refuse {
                    code: 403,
                    reason: "Source Not Allowed",
                    why: "the deployment's country and network rules refuse the source",
                });
            }
            match self
                .access_rules
                .decide_source(&self.database, &tenant, Some(source))
                .await?
            {
                AccessDecision::Allowed => Ok(SessionVerdict::Record { tenant }),
                AccessDecision::Refused => Ok(SessionVerdict::Refuse {
                    code: 403,
                    reason: "Source Not Allowed",
                    why: "the organisation's own access rules refuse the source",
                }),
            }
        })
    }
}

/// What this module does to a recording session on siphon-sip.
pub trait SiprecControl: Send + Sync {
    /// Keep the session's key, organisation and start on the channel, for a restart to find.
    fn remember<'a>(&'a self, taken: &'a Taken) -> VerbFuture<'a>;
    /// Take the session, recorded as one stereo Ogg Opus file per two-party session into `directory`.
    fn accept<'a>(&'a self, directory: &'a str) -> VerbFuture<'a>;
    /// Refuse it with `code`.
    fn reject(&self, code: u16, reason: &'static str) -> VerbFuture<'_>;
}

/// What reaches a session's actor.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionInput {
    /// `RecordingSessionEnded`: every file is closed. Its payload, verbatim.
    SessionEnded(serde_json::Value),
    /// The channel ended (`StasisEnd`), with siphon-sip's reason.
    Ended { reason: String },
}

/// What one session needs besides the session itself.
#[derive(Clone)]
pub struct SiprecServices {
    pub decider: Arc<dyn SiprecDecider>,
    pub history: Arc<dyn CallHistory>,
    pub recordings: Arc<dyn Recordings>,
    pub clock: Arc<dyn Clock>,
}

/// How a session ended, as counted.
pub fn counted(outcome: Outcome) -> CallOutcome {
    match outcome {
        Outcome::Recorded => CallOutcome::SiprecRecorded,
        Outcome::Refused => CallOutcome::SiprecRefused,
        Outcome::Failed => CallOutcome::SiprecFailed,
    }
}

/// What came of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Recorded,
    Refused,
    Failed,
}

/// Decide an offered session, and for one that is taken, record it and keep it.
pub async fn run(
    offer: Offer,
    control: &dyn SiprecControl,
    mailbox: mpsc::Receiver<SessionInput>,
    services: &SiprecServices,
) -> Outcome {
    let tenant = match services.decider.decide(&offer.domain, offer.source).await {
        Ok(SessionVerdict::Record { tenant }) => tenant,
        Ok(SessionVerdict::Refuse { code, reason, why }) => {
            tracing::warn!(
                sip_call_id = %offer.sip_call_id,
                domain = %offer.domain,
                source = %offer.source,
                code,
                why,
                "a SIPREC recording session was refused"
            );
            refuse(control, &offer, code, reason).await;
            return Outcome::Refused;
        }
        Err(error) => {
            tracing::error!(
                sip_call_id = %offer.sip_call_id,
                domain = %offer.domain,
                source = %offer.source,
                %error,
                "a SIPREC recording session could not be decided; refusing it"
            );
            refuse(control, &offer, UNDECIDED.0, UNDECIDED.1).await;
            return Outcome::Failed;
        }
    };
    let key = match siphon_pbx_core::password::random_hex(16) {
        Ok(key) => key,
        Err(error) => {
            tracing::error!(sip_call_id = %offer.sip_call_id, %error, "no key for a SIPREC session's directory; refusing it");
            refuse(control, &offer, UNDECIDED.0, UNDECIDED.1).await;
            return Outcome::Failed;
        }
    };
    let directory = services.recordings.siprec_directory(&key);
    if let Err(error) = tokio::fs::create_dir_all(&directory).await {
        tracing::error!(sip_call_id = %offer.sip_call_id, %error, %directory, "a SIPREC session's directory could not be made; refusing it");
        refuse(control, &offer, UNDECIDED.0, UNDECIDED.1).await;
        return Outcome::Failed;
    }
    let taken = Taken {
        key,
        tenant,
        started_at: services.clock.now(),
    };
    // Before the accept, so a restart between the two still finds a session it can finish.
    if let Err(error) = control.remember(&taken).await {
        tracing::error!(sip_call_id = %offer.sip_call_id, %error, "a SIPREC session's state could not be kept on its channel; refusing it");
        refuse(control, &offer, UNDECIDED.0, UNDECIDED.1).await;
        remove_empty(&directory).await;
        return Outcome::Failed;
    }
    if let Err(error) = control.accept(&directory).await {
        tracing::error!(sip_call_id = %offer.sip_call_id, %error, "a SIPREC session could not be accepted");
        refuse(control, &offer, UNDECIDED.0, UNDECIDED.1).await;
        remove_empty(&directory).await;
        return Outcome::Failed;
    }
    tracing::info!(
        sip_call_id = %offer.sip_call_id,
        organisation = %taken.tenant,
        source = %offer.source,
        "a SIPREC recording session was taken"
    );
    finish(&offer.sip_call_id, &taken, mailbox, services).await
}

/// Finish a session this app took before siphon-pbx restarted: nothing is decided or answered again.
pub async fn resume(
    sip_call_id: &str,
    taken: &Taken,
    mailbox: mpsc::Receiver<SessionInput>,
    services: &SiprecServices,
) -> Outcome {
    tracing::info!(sip_call_id, organisation = %taken.tenant, "a SIPREC recording session was taken up again after a restart");
    finish(sip_call_id, taken, mailbox, services).await
}

async fn refuse(control: &dyn SiprecControl, offer: &Offer, code: u16, reason: &'static str) {
    if let Err(error) = control.reject(code, reason).await {
        tracing::warn!(sip_call_id = %offer.sip_call_id, %error, code, "a SIPREC session's refusal did not go through");
    }
}

/// Wait for the session to end, then keep it.
async fn finish(
    sip_call_id: &str,
    taken: &Taken,
    mut mailbox: mpsc::Receiver<SessionInput>,
    services: &SiprecServices,
) -> Outcome {
    let directory = services.recordings.siprec_directory(&taken.key);
    let mut ended = None;
    let mut reason = None;
    while let Some(input) = mailbox.recv().await {
        match input {
            SessionInput::SessionEnded(payload) => ended = Some(payload),
            SessionInput::Ended { reason: said } => {
                reason = Some(said);
                break;
            }
        }
    }
    let Some(ended) = ended else {
        // siphon-sip sends RecordingSessionEnded before StasisEnd for every session it ends; one that ends
        // without it was lost with its connection. Its files, if any, stay for the retention sweep.
        tracing::error!(
            sip_call_id,
            organisation = %taken.tenant,
            reason = reason.as_deref().unwrap_or("the event stream closed"),
            %directory,
            "a SIPREC session ended without saying which files it recorded; nothing is kept"
        );
        return Outcome::Failed;
    };
    keep(sip_call_id, taken, &directory, &ended, services).await
}

/// One recorded file, as `RecordingSessionEnded` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Recorded {
    path: String,
    /// The file's own name, which is unique within the session's directory.
    name: String,
}

/// The files `ended` lists that are directly inside `directory`, in the order listed. A file anywhere else
/// is left alone and said: a path from an event is never followed out of the session's own directory.
fn recorded_files(sip_call_id: &str, directory: &str, ended: &serde_json::Value) -> Vec<Recorded> {
    let listed = ended
        .get("recordings")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    listed
        .iter()
        .filter_map(|recording| {
            let path = recording.get("path").and_then(serde_json::Value::as_str)?;
            match inside(directory, path) {
                Some(name) => Some(Recorded {
                    path: path.to_owned(),
                    name,
                }),
                None => {
                    tracing::error!(sip_call_id, path, %directory, "a SIPREC session reported a file outside its own directory; it is not read");
                    None
                }
            }
        })
        .collect()
}

/// The file name of `path` when it is a plain file name directly inside `directory`, else `None`.
fn inside(directory: &str, path: &str) -> Option<String> {
    let path = Path::new(path);
    if path.parent()? != Path::new(directory) {
        return None;
    }
    let mut components = path.strip_prefix(directory).ok()?.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) => name.to_str().map(str::to_owned),
        _ => None,
    }
}

/// Write the session as a call, import its files and make its upload due.
async fn keep(
    sip_call_id: &str,
    taken: &Taken,
    directory: &str,
    ended: &serde_json::Value,
    services: &SiprecServices,
) -> Outcome {
    let files = recorded_files(sip_call_id, directory, ended);
    let metadata = ended
        .get("metadata")
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let sides = core_siprec::sides(&metadata);
    let number = |participant: Option<&core_siprec::Participant>| {
        participant
            .and_then(|participant| incoming::uri_user(&participant.aor).flatten())
            .unwrap_or_default()
    };
    let call = SiprecCall {
        tenant: taken.tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        caller_number: number(sides.left.as_ref()),
        caller_name: sides
            .left
            .as_ref()
            .and_then(|left| left.name.clone())
            .unwrap_or_default(),
        dialled_number: number(sides.right.as_ref()),
        started_at: taken.started_at,
        ended_at: services.clock.now().max(taken.started_at),
        recorded_parts: u32::try_from(files.len()).unwrap_or(u32::MAX),
        metadata,
    };
    let call_id = match services.history.record_siprec(&call).await {
        Ok(call_id) => call_id,
        Err(error) => {
            tracing::error!(sip_call_id, organisation = %taken.tenant, %error, %directory, "a SIPREC session could not be written as a call; its files are kept for the sweep");
            return Outcome::Failed;
        }
    };
    let mut stored = 0u32;
    for (index, file) in files.iter().enumerate() {
        let position = i32::try_from(index).unwrap_or(i32::MAX - 1) + 1;
        let audio = match services.recordings.completed_call(&file.path).await {
            Ok(Some(audio)) => audio,
            Ok(None) => {
                tracing::error!(sip_call_id, call_id, position, path = %file.path, "a SIPREC recording holds no audio; nothing is stored for it");
                remove_file(&file.path).await;
                continue;
            }
            Err(error) => {
                tracing::error!(sip_call_id, call_id, position, path = %file.path, %error, "a SIPREC recording could not be read; the file is kept");
                continue;
            }
        };
        // The session's key and the file's name, which together are unique across every session, so storing
        // the same file twice is a no-op.
        let key = format!("{SIPREC_DIRECTORY_PREFIX}{}/{}", taken.key, file.name);
        let part = NewPart {
            position,
            started_at: taken.started_at,
            key: &key,
            format: Format::OggOpus,
            source: Source::Siprec,
            audio: &audio,
        };
        match services
            .history
            .store_recording_part(&taken.tenant, &call_id, &part)
            .await
        {
            Ok(_) => {
                stored += 1;
                remove_file(&file.path).await;
            }
            Err(error) => {
                tracing::error!(sip_call_id, call_id, position, %error, "a SIPREC recording could not be stored; the file is kept");
            }
        }
    }
    remove_empty(directory).await;
    if let Err(error) = services.history.recordings_imported(&call_id, stored).await {
        tracing::error!(call_id, %error, "a SIPREC session's recording is stored but its upload could not be made due; it is sent when its wait ends");
    }
    if usize::try_from(stored).ok() == Some(files.len()) {
        tracing::info!(
            sip_call_id,
            call_id,
            parts = stored,
            "a SIPREC recording session is stored"
        );
        Outcome::Recorded
    } else {
        tracing::error!(
            sip_call_id,
            call_id,
            parts = stored,
            listed = files.len(),
            "a SIPREC recording session is stored only in part"
        );
        Outcome::Failed
    }
}

async fn remove_file(path: &str) {
    if let Err(error) = tokio::fs::remove_file(path).await {
        tracing::error!(%error, path, "a SIPREC recording's file could not be removed");
    }
}

/// Remove the session's directory when nothing is left in it. A directory that still holds a file the import
/// kept stays, for the retention sweep.
async fn remove_empty(directory: &str) {
    if let Err(error) = tokio::fs::remove_dir(directory).await {
        tracing::debug!(%error, directory, "a SIPREC session's directory was not removed");
    }
}

#[cfg(test)]
mod tests;
