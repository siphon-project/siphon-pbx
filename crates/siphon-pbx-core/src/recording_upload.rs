//! Sending each recorded call, with its facts and its audio, to the organisation's receiver.
//!
//! **What is sent.** One `multipart/form-data` POST per call that recorded something, after the call has ended
//! and every part of its recording is imported. A call that recorded nothing sends nothing. The first part is
//! `metadata` (JSON, [`metadata`]); then `audio_1` to `audio_n`, one per recording part in order, `audio/ogg`
//! named `<recording_id>.opus` (`audio/wav` and `.wav` for a part recorded before recordings were Ogg Opus).
//! The receiver is told who sent it with `Authorization: Bearer <token>` and that the body is ours with
//! `X-Siphon-Timestamp` and `X-Siphon-Signature` ([`crate::recording_delivery::sign`]).
//!
//! **When it is queued.** `enqueue` writes the outbox row in the same transaction as the call's record
//! ([`crate::calls::record`]), when the call recorded something and the organisation has a receiver at that
//! moment (a receiver set later does not send calls that already ended). The row starts
//! `awaiting_recordings`, because the audio is imported after the record is written; the end of the import
//! ([`recordings_imported`]) makes it `due` and wakes the worker. A crash between the two cannot lose the
//! upload: a row still waiting after [`Policy::awaiting_limit`] is made due by the worker and sent with the
//! parts that exist, the metadata saying how many are missing.
//!
//! **How it is sent.** The worker takes one due row at a time with `FOR UPDATE SKIP LOCKED` and moves its
//! `next_attempt_at` ahead by a lease, so several nodes can run it and a worker that dies mid-send leaves the
//! row to be taken up again. Only a 2xx is success. Anything else, a timeout included, is tried again after a
//! doubling wait; after [`Policy::most_attempts`] the row is `dead`. **A dead row is kept**, unlike the
//! voicemail outbox's, because an administrator can see why and send it again ([`resend`]). One call's failure
//! never blocks the next: a pass takes rows one at a time and each ends in its own outcome.
//!
//! **What is unsendable, not retried.** No receiver set any more, a receiver address the operator's private
//! networks no longer allow, a call whose audio retention already removed: the row goes `dead` at once with
//! the reason, since trying again changes nothing until somebody does.

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use siphon_pbx_flow::numbers::{self, NumberPlan};
use tokio_postgres::GenericClient;

use crate::calls::CallVoiceBot;
use crate::db::Database;
use crate::error::{Error, Result, parse_stored};
use crate::https::{self, HttpError, Limits, Request};
use crate::outbox::{Wake, backoff};
use crate::recording_delivery::{self, Receiver};
use crate::seal::MasterKey;
use crate::voice_bots::PrivateNetworks;
use crate::{TenantId, call_context, is_uuid, time};

/// How often the worker looks at the outbox when nothing wakes it: the backstop for a retry coming due, for a
/// row queued by another instance and for one still waiting on its audio.
const POLL_EVERY: Duration = Duration::from_secs(30);
/// The most rows one pass takes up.
const PASS_LIMIT: usize = 200;
/// The longest reason kept for an attempt that did not finish, in characters.
const MAX_REASON: usize = 1000;
/// How much of a receiver's answer is read, and how much of it is kept in a reason.
pub(crate) const MAX_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_ANSWER_IN_REASON: usize = 200;
/// How long a delivered row is kept before the sweep removes it.
pub const DELIVERED_KEPT_DAYS: u16 = 7;
/// The version of the metadata's shape. A field may be added within a version; none is renamed, retyped or
/// given a new meaning without it moving.
pub const METADATA_VERSION: u8 = 1;

/// How the outbox is worked.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// How long after a first failed attempt the next one is made. It doubles with every attempt after,
    /// up to [`Policy::longest_wait`].
    pub first_retry: Duration,
    /// The longest wait between two attempts.
    pub longest_wait: Duration,
    /// How many attempts a call gets before it is `dead`.
    pub most_attempts: i32,
    /// How long a row taken up is kept from every other worker.
    pub lease: Duration,
    /// How long a row may wait on its audio before it is sent with what exists.
    pub awaiting_limit: Duration,
    /// How long one request may take in total, upload included.
    pub request_deadline: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            first_retry: Duration::from_secs(60),
            longest_wait: Duration::from_secs(3600),
            // 1 + 2 + 4 + 8 + 16 + 32 minutes and then an hour: about two hours of a receiver being down.
            most_attempts: 8,
            // Longer than a request may take, so a slow upload is not taken up a second time.
            lease: Duration::from_secs(15 * 60),
            awaiting_limit: Duration::from_secs(10 * 60),
            request_deadline: Duration::from_secs(5 * 60),
        }
    }
}

/// Where a call's upload is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    AwaitingRecordings,
    Due,
    Delivered,
    Dead,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingRecordings => "awaiting_recordings",
            Self::Due => "due",
            Self::Delivered => "delivered",
            Self::Dead => "dead",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        [
            Self::AwaitingRecordings,
            Self::Due,
            Self::Delivered,
            Self::Dead,
        ]
        .into_iter()
        .find(|state| state.as_str() == text)
        .ok_or_else(|| {
            Error::Invalid(format!(
                "{text:?} is not a delivery state: use awaiting_recordings, due, delivered or dead"
            ))
        })
    }
}

/// Queue the call `call_id` of `tenant` for upload, in the transaction that writes its record. Nothing is
/// queued when the organisation has no receiver. `parts` is how many parts its recording was written as.
pub(crate) async fn enqueue(
    client: &impl GenericClient,
    call_id: &str,
    tenant: &TenantId,
    parts: u32,
) -> Result<bool> {
    let parts = i32::try_from(parts).unwrap_or(i32::MAX);
    if parts < 1 {
        return Ok(false);
    }
    let queued = client
        .execute(
            &format!(
                "INSERT INTO recording_upload_outbox (call_id, tenant_id, state, expected_parts)
                 SELECT $1::text::uuid, $2::text::uuid, 'awaiting_recordings', $3
                 WHERE {}",
                recording_delivery::HAS_A_RECEIVER
            ),
            &[&call_id, &tenant.as_str(), &parts],
        )
        .await?;
    Ok(queued > 0)
}

/// Say the call's audio is imported and `stored` of its parts are in the database. A row still waiting is made
/// due now, and answers true; with nothing stored there is nothing to send, so it is dropped instead. A row
/// the worker already took up after the wait ran out is left to it.
pub async fn recordings_imported(database: &Database, call_id: &str, stored: u32) -> Result<bool> {
    if !is_uuid(call_id) {
        return Ok(false);
    }
    let connection = database.get().await?;
    if stored == 0 {
        connection
            .execute(
                "DELETE FROM recording_upload_outbox
                 WHERE call_id = $1::text::uuid AND state = 'awaiting_recordings'",
                &[&call_id],
            )
            .await?;
        return Ok(false);
    }
    let moved = connection
        .execute(
            "UPDATE recording_upload_outbox SET state = 'due', next_attempt_at = now()
             WHERE call_id = $1::text::uuid AND state = 'awaiting_recordings'",
            &[&call_id],
        )
        .await?;
    Ok(moved > 0)
}

/// One call's upload as the console lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delivery {
    pub call_id: String,
    pub sip_call_id: String,
    pub call_started_at: jiff::Timestamp,
    pub state: State,
    pub attempts: i32,
    pub expected_parts: i32,
    /// When the next attempt is made, for a row that is `due`.
    pub next_attempt_at: jiff::Timestamp,
    /// Why the last attempt did not succeed.
    pub last_error: Option<String>,
    /// The status the receiver last answered, when it answered.
    pub last_status: Option<i32>,
    pub queued_at: jiff::Timestamp,
    pub delivered_at: Option<jiff::Timestamp>,
    /// Whether the call still has audio to send: false once retention removed it, which is when a resend is
    /// refused.
    pub audio_kept: bool,
}

/// The most deliveries a list answers.
pub const MAX_LIST: i64 = 500;

/// The organisation's deliveries, newest first, optionally only those in `state`.
pub async fn list(
    database: &Database,
    tenant: &TenantId,
    state: Option<State>,
    limit: i64,
) -> Result<Vec<Delivery>> {
    let limit = limit.clamp(1, MAX_LIST);
    let state = state.map(State::as_str);
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT o.call_id::text, c.sip_call_id, c.started_at, o.state, o.attempts, o.expected_parts,
                    o.next_attempt_at, o.last_error, o.last_status, o.created_at, o.delivered_at,
                    EXISTS (SELECT 1 FROM call_recordings r WHERE r.call_id = o.call_id)
             FROM recording_upload_outbox o
             JOIN calls c ON c.id = o.call_id
             WHERE o.tenant_id = $1::text::uuid AND ($2::text IS NULL OR o.state = $2)
             ORDER BY o.created_at DESC, o.call_id DESC
             LIMIT $3",
            &[&tenant.as_str(), &state, &limit],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Delivery {
                call_id: row.get(0),
                sip_call_id: row.get(1),
                call_started_at: time::timestamp(row.get(2))?,
                state: State::parse(row.get(3))?,
                attempts: row.get(4),
                expected_parts: row.get(5),
                next_attempt_at: time::timestamp(row.get(6))?,
                last_error: row.get(7),
                last_status: row.get(8),
                queued_at: time::timestamp(row.get(9))?,
                delivered_at: row
                    .get::<_, Option<std::time::SystemTime>>(10)
                    .map(time::timestamp)
                    .transpose()?,
                audio_kept: row.get(11),
            })
        })
        .collect()
}

/// Send a call's upload again: from the start, with its attempts counted afresh. Allowed for a `dead` upload
/// and for a `delivered` one (the receiver may have lost it); refused for one still queued, and when retention
/// already removed the call's audio, since there would be nothing to send.
pub async fn resend(database: &Database, tenant: &TenantId, call_id: &str) -> Result<()> {
    if !is_uuid(call_id) {
        return Err(Error::NotFound("delivery"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT state, EXISTS (SELECT 1 FROM call_recordings r WHERE r.call_id = o.call_id)
             FROM recording_upload_outbox o
             WHERE o.call_id = $1::text::uuid AND o.tenant_id = $2::text::uuid FOR UPDATE",
            &[&call_id, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("delivery"))?;
    let state = State::parse(row.get(0))?;
    if matches!(state, State::AwaitingRecordings | State::Due) {
        return Err(Error::Conflict(
            "this call's upload is still queued and will be sent; there is nothing to resend yet"
                .to_owned(),
        ));
    }
    if !row.get::<_, bool>(1) {
        return Err(Error::Conflict(
            "this call's audio has been removed by the recording retention, so there is nothing left to send"
                .to_owned(),
        ));
    }
    transaction
        .execute(
            "UPDATE recording_upload_outbox
             SET state = 'due', attempts = 0, next_attempt_at = now(), last_error = NULL,
                 last_status = NULL, delivered_at = NULL
             WHERE call_id = $1::text::uuid",
            &[&call_id],
        )
        .await?;
    transaction.commit().await?;
    Ok(())
}

/// What the deployment's outbox holds, for `/metrics`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Uploads due now or later, waiting for a worker or for a retry.
    pub due: i64,
    /// Uploads waiting on their call's audio.
    pub awaiting_recordings: i64,
    /// Uploads given up, kept for a resend.
    pub dead: i64,
}

pub async fn counts(database: &Database) -> Result<Counts> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT count(*) FILTER (WHERE state = 'due'),
                    count(*) FILTER (WHERE state = 'awaiting_recordings'),
                    count(*) FILTER (WHERE state = 'dead')
             FROM recording_upload_outbox",
            &[],
        )
        .await?;
    Ok(Counts {
        due: row.get(0),
        awaiting_recordings: row.get(1),
        dead: row.get(2),
    })
}

/// Remove the uploads that are done with, as the leader: a delivered one after [`DELIVERED_KEPT_DAYS`], a dead
/// one after `dead_kept_days` (the recording retention), so the list is what somebody can still act on.
/// What the deployment does with no retention policy for uploads; with one,
/// [`crate::retention_sweep::run`] gives both states the policy's window.
pub async fn prune(
    database: &Database,
    leader: &crate::instances::Registration,
    dead_kept_days: u16,
    now: jiff::Timestamp,
) -> Result<Option<u64>> {
    if !crate::retention_sweep::leads(database, leader).await? {
        return Ok(None);
    }
    let delivered_before =
        now - jiff::SignedDuration::from_hours(24 * i64::from(DELIVERED_KEPT_DAYS));
    let dead_before = now - jiff::SignedDuration::from_hours(24 * i64::from(dead_kept_days));
    let mut removed = 0;
    for organisation in crate::retention_sweep::organisations(database).await? {
        if organisation.held {
            continue;
        }
        let Some((rows, _)) = crate::retention_sweep::outboxes(
            database,
            leader,
            &organisation.id,
            delivered_before,
            dead_before,
        )
        .await?
        else {
            break;
        };
        removed += rows;
    }
    Ok(Some(removed))
}

// ---------------------------------------------------------------------------------------------------------------
// The metadata
// ---------------------------------------------------------------------------------------------------------------

/// The facts of a call as the metadata is built from them: read from the call's row, its flow, trunk and
/// organisation, then turned into JSON by [`metadata`], which does no I/O.
#[derive(Debug, Clone)]
pub struct CallFacts {
    pub call_id: String,
    pub sip_call_id: String,
    pub organisation: call_context::OrganisationContext,
    pub plan: Option<NumberPlan>,
    pub direction: Option<String>,
    pub caller_number: String,
    pub caller_name: String,
    pub caller_withheld: Option<bool>,
    pub dialled_number: String,
    pub trunk: Option<(String, Option<String>)>,
    pub started_at: jiff::Timestamp,
    pub answered_at: Option<jiff::Timestamp>,
    pub ended_at: jiff::Timestamp,
    pub ended_by: Option<String>,
    /// The call's stored outcome, as the flow executor serialised it.
    pub outcome: Value,
    pub flow: Option<(String, Option<String>, i32)>,
    pub voice_bots: Vec<CallVoiceBot>,
    /// For a recording session another PBX sent (SIPREC), its final metadata in siphon-sip's
    /// `recording_session` shape; `None` for a call this PBX recorded itself.
    pub siprec: Option<Value>,
}

/// One part of the recording as it is sent.
#[derive(Debug, Clone)]
pub struct SentPart {
    pub recording_id: String,
    pub position: i32,
    pub started_at: jiff::Timestamp,
    pub duration_ms: i64,
    pub format: crate::call_recordings::Format,
    pub channels: i16,
    pub audio: Vec<u8>,
}

/// How a stored outcome reads for a receiver: `completed`, `transferred` (with where and how), `no_answer`,
/// `busy` or `failed` (with why), plus `detail`, the flow's own name for what happened, so nothing is lost
/// by the grouping.
pub fn outcome(stored: &Value) -> Value {
    let detail = stored
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let text = |field: &str| stored.get(field).and_then(Value::as_str);
    match detail {
        "transferred" => json!({
            "kind": "transferred",
            "destination": text("to"),
            "mode": text("mode"),
            "detail": detail,
        }),
        "rejected" if text("cause") == Some("busy") => {
            json!({"kind": "busy", "detail": detail})
        }
        "rejected" => json!({
            "kind": "failed",
            "reason": text("cause").unwrap_or("rejected"),
            "detail": detail,
        }),
        "relayed" => {
            let code = stored.get("code").and_then(Value::as_u64).unwrap_or(0);
            match code {
                486 | 600 | 603 => json!({"kind": "busy", "code": code, "detail": detail}),
                408 | 480 | 487 => json!({"kind": "no_answer", "code": code, "detail": detail}),
                _ => json!({
                    "kind": "failed",
                    "reason": format!("the far end answered {code}"),
                    "code": code,
                    "detail": detail,
                }),
            }
        }
        "flow_error" => json!({
            "kind": "failed",
            "reason": text("message").unwrap_or("the flow could not continue"),
            "detail": detail,
        }),
        _ => json!({"kind": "completed", "detail": detail}),
    }
}

/// The metadata part of an upload: the call's facts, as JSON. Pure.
///
/// A caller who withheld their identity has neither number nor name in it, as in a voice bot's call context.
/// `expected_parts` is how many parts the recording was written as; when fewer are `sent` the upload says so
/// (`complete: false`, `missing_recordings`).
pub fn metadata(facts: &CallFacts, sent: &[SentPart], expected_parts: i32) -> Value {
    let plan = facts.plan.as_ref();
    let withheld = facts.caller_withheld == Some(true);
    let (caller_number, caller_national) = if withheld {
        (None, None)
    } else {
        numbers::delivered_forms(plan, Some(facts.caller_number.as_str()))
    };
    let caller_name = (!withheld && !facts.caller_name.is_empty()).then_some(&facts.caller_name);
    let (called_number, called_national) =
        numbers::delivered_forms(plan, Some(facts.dialled_number.as_str()));
    let duration_ms = i64::try_from(
        facts
            .ended_at
            .duration_since(facts.started_at)
            .as_millis()
            .max(0),
    )
    .unwrap_or(i64::MAX);
    let last_bot = facts.voice_bots.last();
    let recordings: Vec<Value> = sent
        .iter()
        .enumerate()
        .map(|(index, part)| {
            json!({
                "recording_id": part.recording_id,
                "position": part.position,
                "started_at": part.started_at.to_string(),
                "duration_ms": part.duration_ms,
                "format": part.format.as_str(),
                "channels": part.channels,
                "field": field_name(index),
            })
        })
        .collect();
    let missing =
        (i64::from(expected_parts) - i64::try_from(sent.len()).unwrap_or(i64::MAX)).max(0);
    json!({
        "version": METADATA_VERSION,
        "call_id": facts.call_id,
        "sip_call_id": facts.sip_call_id,
        "organisation": {
            "id": facts.organisation.id.as_str(),
            "external_ref": facts.organisation.external_ref,
            "name": facts.organisation.name,
        },
        "direction": facts.direction,
        "caller": {
            "number": caller_number,
            "national": caller_national,
            "name": caller_name,
            "withheld": facts.caller_withheld,
        },
        "called": {"number": called_number, "national": called_national},
        "trunk": facts.trunk.as_ref().map(|(id, name)| json!({"id": id, "name": name})),
        "started_at": facts.started_at.to_string(),
        "answered_at": facts.answered_at.map(|at| at.to_string()),
        "ended_at": facts.ended_at.to_string(),
        "duration_ms": duration_ms,
        "ended_by": facts.ended_by,
        "outcome": outcome(&facts.outcome),
        "flow": facts.flow.as_ref().map(|(id, name, version)| json!({"id": id, "name": name, "version": version})),
        "bot": last_bot.map(|bot| json!({"name": bot.name, "report": bot.report})),
        "voice_bots": facts.voice_bots.iter().map(|bot| json!({"id": bot.id, "name": bot.name, "report": bot.report})).collect::<Vec<_>>(),
        "source": if facts.siprec.is_some() { "siprec" } else { "own" },
        "siprec": facts.siprec.as_ref().map(crate::siprec::delivered),
        "recordings": recordings,
        "complete": missing == 0,
        "missing_recordings": missing,
    })
}

/// The multipart field of the `index`th part (counting from 0): `audio_1`, `audio_2`, ...
fn field_name(index: usize) -> String {
    format!("audio_{}", index + 1)
}

/// Read the call's facts, or `None` when the call is gone.
pub async fn read_facts(client: &impl GenericClient, call_id: &str) -> Result<Option<CallFacts>> {
    let Some(row) = client
        .query_opt(
            "SELECT calls.tenant_id::text, calls.sip_call_id, calls.dialled_number, calls.caller_number,
                    calls.caller_name, calls.started_at, calls.answered_at, calls.ended_at,
                    calls.ended_by, calls.direction, calls.caller_withheld, calls.outcome::text,
                    calls.flow_id::text, flows.name, calls.flow_version, calls.trunk_id::text, trunks.name,
                    calls.voice_bots::text, calls.siprec::text
             FROM calls
             LEFT JOIN flows ON flows.tenant_id = calls.tenant_id AND flows.id = calls.flow_id
             LEFT JOIN trunks ON trunks.tenant_id = calls.tenant_id AND trunks.id = calls.trunk_id
             WHERE calls.id = $1::text::uuid",
            &[&call_id],
        )
        .await?
    else {
        return Ok(None);
    };
    let tenant = TenantId::new(row.get::<_, String>(0));
    let (organisation, plan) = call_context::organisation(client, &tenant).await?;
    let voice_bots = row
        .get::<_, Option<String>>(17)
        .map(|json| parse_stored::<Vec<CallVoiceBot>>("call voice bots", &json))
        .transpose()?
        .unwrap_or_default();
    Ok(Some(CallFacts {
        call_id: call_id.to_owned(),
        sip_call_id: row.get(1),
        organisation,
        plan,
        direction: row.get(9),
        caller_number: row.get(3),
        caller_name: row.get(4),
        caller_withheld: row.get(10),
        dialled_number: row.get(2),
        trunk: row
            .get::<_, Option<String>>(15)
            .map(|id| (id, row.get::<_, Option<String>>(16))),
        started_at: time::timestamp(row.get(5))?,
        answered_at: row
            .get::<_, Option<std::time::SystemTime>>(6)
            .map(time::timestamp)
            .transpose()?,
        ended_at: time::timestamp(row.get(7))?,
        ended_by: row.get(8),
        outcome: parse_stored("call outcome", row.get::<_, &str>(11))?,
        flow: row
            .get::<_, Option<String>>(12)
            .map(|id| (id, row.get::<_, Option<String>>(13), row.get::<_, i32>(14))),
        voice_bots,
        siprec: row
            .get::<_, Option<String>>(18)
            .map(|json| parse_stored::<Value>("SIPREC session metadata", &json))
            .transpose()?,
    }))
}

/// The call's recording parts with their audio, in order.
async fn read_parts(client: &impl GenericClient, call_id: &str) -> Result<Vec<SentPart>> {
    let rows = client
        .query(
            "SELECT id::text, position, started_at, duration_ms, format, channels, audio
             FROM call_recordings WHERE call_id = $1::text::uuid ORDER BY position",
            &[&call_id],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(SentPart {
                recording_id: row.get(0),
                position: row.get(1),
                started_at: time::timestamp(row.get(2))?,
                duration_ms: row.get(3),
                format: crate::call_recordings::Format::parse(row.get(4))?,
                channels: row.get(5),
                audio: row.get(6),
            })
        })
        .collect()
}

/// The whole request body for a call: the metadata, then each part's audio. Returns the `Content-Type` and
/// the body. Pure apart from the random boundary.
pub fn form(
    facts: &CallFacts,
    parts: Vec<SentPart>,
    expected_parts: i32,
) -> Result<crate::multipart::Encoded> {
    let document = metadata(facts, &parts, expected_parts);
    let mut fields = Vec::with_capacity(parts.len() + 1);
    fields.push(crate::multipart::Part {
        name: "metadata".to_owned(),
        filename: None,
        content_type: "application/json".to_owned(),
        body: serde_json::to_vec(&document).map_err(|error| Error::Corrupt {
            what: "upload metadata",
            reason: error.to_string(),
        })?,
    });
    for (index, part) in parts.into_iter().enumerate() {
        let (content_type, extension) = match part.format {
            crate::call_recordings::Format::OggOpus => ("audio/ogg", "opus"),
            crate::call_recordings::Format::Wav => ("audio/wav", "wav"),
        };
        fields.push(crate::multipart::Part {
            name: field_name(index),
            filename: Some(format!("{}.{extension}", part.recording_id)),
            content_type: content_type.to_owned(),
            body: part.audio,
        });
    }
    crate::multipart::encode_with_system_random(&fields).map_err(|error| Error::Corrupt {
        what: "upload body",
        reason: error.to_string(),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------------------------------------------

/// The worker that sends what the outbox holds.
#[derive(Clone)]
pub struct Worker {
    database: Database,
    key: Option<Arc<MasterKey>>,
    private_networks: Arc<PrivateNetworks>,
    policy: Policy,
}

/// An upload as a worker takes it up.
struct Taken {
    call_id: String,
    tenant: TenantId,
    attempts: i32,
    expected_parts: i32,
}

/// How one attempt ended.
#[derive(Debug)]
enum Attempt {
    Delivered {
        status: u16,
    },
    /// May succeed next time: a refusal, a timeout, an unreachable receiver.
    Retry {
        reason: String,
        status: Option<u16>,
    },
    /// Cannot succeed until somebody changes something: kept as `dead` at once.
    Unsendable(String),
}

/// What one pass over the outbox did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pass {
    pub taken_up: usize,
    pub delivered: usize,
}

impl Worker {
    pub fn new(
        database: Database,
        key: Option<Arc<MasterKey>>,
        private_networks: Arc<PrivateNetworks>,
        policy: Policy,
    ) -> Self {
        Self {
            database,
            key,
            private_networks,
            policy,
        }
    }

    /// Work the outbox until the process ends: a pass now, then one whenever `wake` says an upload became due
    /// and at least every 30 seconds.
    pub async fn run(self, wake: Wake) {
        loop {
            if let Err(error) = self.send_due().await {
                tracing::warn!(%error, "the recording upload outbox could not be worked; trying again shortly");
            }
            tokio::select! {
                () = wake.woken() => {}
                () = tokio::time::sleep(POLL_EVERY) => {}
            }
        }
    }

    /// Take up every upload that is due, one at a time, and send it.
    pub async fn send_due(&self) -> Result<Pass> {
        let mut pass = Pass::default();
        while pass.taken_up < PASS_LIMIT {
            let Some(taken) = self.take_next().await? else {
                break;
            };
            pass.taken_up += 1;
            let attempt = self.attempt(&taken).await;
            if matches!(attempt, Attempt::Delivered { .. }) {
                pass.delivered += 1;
            }
            self.finish(&taken, attempt).await?;
        }
        Ok(pass)
    }

    /// The next upload due, taken from every other worker for the length of the lease. A row that has waited
    /// on its audio longer than the limit is taken as well, and so becomes `due`.
    async fn take_next(&self) -> Result<Option<Taken>> {
        let connection = self.database.get().await?;
        let lease = self.policy.lease.as_secs_f64();
        let awaiting = self.policy.awaiting_limit.as_secs_f64();
        let row = connection
            .query_opt(
                "UPDATE recording_upload_outbox
                 SET attempts = attempts + 1, state = 'due',
                     next_attempt_at = now() + make_interval(secs => $1)
                 WHERE call_id = (
                     SELECT call_id FROM recording_upload_outbox
                     WHERE (state = 'due' AND next_attempt_at <= now())
                        OR (state = 'awaiting_recordings'
                            AND created_at <= now() - make_interval(secs => $2))
                     ORDER BY next_attempt_at, call_id
                     LIMIT 1
                     FOR UPDATE SKIP LOCKED
                 )
                 RETURNING call_id::text, tenant_id::text, attempts, expected_parts",
                &[&lease, &awaiting],
            )
            .await?;
        Ok(row.map(|row| Taken {
            call_id: row.get(0),
            tenant: TenantId::new(row.get::<_, String>(1)),
            attempts: row.get(2),
            expected_parts: row.get(3),
        }))
    }

    async fn finish(&self, taken: &Taken, attempt: Attempt) -> Result<()> {
        let connection = self.database.get().await?;
        match attempt {
            Attempt::Delivered { status } => {
                tracing::info!(
                    call_id = %taken.call_id,
                    tenant = %taken.tenant.as_str(),
                    attempts = taken.attempts,
                    status,
                    "a recorded call was delivered to the receiver"
                );
                connection
                    .execute(
                        "UPDATE recording_upload_outbox
                         SET state = 'delivered', delivered_at = now(), last_error = NULL,
                             last_status = $2
                         WHERE call_id = $1::text::uuid",
                        &[&taken.call_id, &i32::from(status)],
                    )
                    .await?;
            }
            Attempt::Retry { reason, status } if taken.attempts < self.policy.most_attempts => {
                let wait = backoff(
                    self.policy.first_retry,
                    self.policy.longest_wait,
                    taken.attempts,
                );
                tracing::warn!(
                    call_id = %taken.call_id,
                    tenant = %taken.tenant.as_str(),
                    attempts = taken.attempts,
                    retry_in_secs = wait.as_secs(),
                    reason = %reason,
                    "a recorded call was not delivered; it will be tried again"
                );
                connection
                    .execute(
                        "UPDATE recording_upload_outbox
                         SET state = 'due', next_attempt_at = now() + make_interval(secs => $2),
                             last_error = $3, last_status = $4
                         WHERE call_id = $1::text::uuid",
                        &[
                            &taken.call_id,
                            &wait.as_secs_f64(),
                            &truncated(&reason),
                            &status.map(i32::from),
                        ],
                    )
                    .await?;
            }
            Attempt::Retry { reason, status } => {
                self.give_up(&connection, taken, &reason, status).await?;
            }
            Attempt::Unsendable(reason) => {
                self.give_up(&connection, taken, &reason, None).await?;
            }
        }
        Ok(())
    }

    async fn give_up(
        &self,
        connection: &crate::db::Connection,
        taken: &Taken,
        reason: &str,
        status: Option<u16>,
    ) -> Result<()> {
        tracing::error!(
            call_id = %taken.call_id,
            tenant = %taken.tenant.as_str(),
            attempts = taken.attempts,
            reason = %reason,
            "a recorded call was not delivered and is given up; it is kept and can be sent again from the console"
        );
        connection
            .execute(
                "UPDATE recording_upload_outbox
                 SET state = 'dead', last_error = $2, last_status = $3
                 WHERE call_id = $1::text::uuid",
                &[&taken.call_id, &truncated(reason), &status.map(i32::from)],
            )
            .await?;
        Ok(())
    }

    /// One attempt: read what is to be sent, send it, and say how it went.
    async fn attempt(&self, taken: &Taken) -> Attempt {
        let connection = match self.database.get().await {
            Ok(connection) => connection,
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the database could not be reached: {error}"),
                    status: None,
                };
            }
        };
        let receiver = match recording_delivery::resolve(
            &*connection,
            self.key.as_deref(),
            &taken.tenant,
        )
        .await
        {
            Ok(Some(receiver)) => receiver,
            Ok(None) => {
                return Attempt::Unsendable(
                    "no receiver is set for this organisation any more, so there is nowhere to send it"
                        .to_owned(),
                );
            }
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the receiver's settings could not be read: {error}"),
                    status: None,
                };
            }
        };
        // Checked again here, so narrowing the operator's private networks stops sends to a receiver that is
        // no longer on one rather than trusting what was true when the address was saved.
        if let Err(error) = recording_delivery::check_url(&receiver.url, &self.private_networks) {
            return Attempt::Unsendable(error.to_string());
        }
        let facts = match read_facts(&*connection, &taken.call_id).await {
            Ok(Some(facts)) => facts,
            Ok(None) => return Attempt::Unsendable("the call's record is gone".to_owned()),
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the call could not be read: {error}"),
                    status: None,
                };
            }
        };
        let parts = match read_parts(&*connection, &taken.call_id).await {
            Ok(parts) => parts,
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the call's audio could not be read: {error}"),
                    status: None,
                };
            }
        };
        drop(connection);
        if parts.is_empty() {
            return Attempt::Unsendable(
                "the call has no stored audio: it was removed by the recording retention, or its import failed"
                    .to_owned(),
            );
        }
        let encoded = match form(&facts, parts, taken.expected_parts) {
            Ok(encoded) => encoded,
            Err(error) => {
                return Attempt::Unsendable(format!("the upload could not be built: {error}"));
            }
        };
        match self.post(&receiver, encoded).await {
            Ok(response) if response.is_success() => Attempt::Delivered {
                status: response.status,
            },
            Ok(response) => Attempt::Retry {
                reason: format!(
                    "the receiver answered {}{}",
                    response.status,
                    answer_text(&response.body)
                ),
                status: Some(response.status),
            },
            Err(error) => Attempt::Retry {
                reason: error.to_string(),
                status: None,
            },
        }
    }

    /// Sign and send one body.
    async fn post(
        &self,
        receiver: &Receiver,
        encoded: crate::multipart::Encoded,
    ) -> std::result::Result<https::Response, HttpError> {
        let timestamp = jiff::Timestamp::now().as_second().to_string();
        let signature =
            recording_delivery::sign(receiver.signing_secret(), &timestamp, &encoded.body);
        let mut request = Request::post(&receiver.url, &encoded.content_type, encoded.body)?
            .secret_header("authorization", &format!("Bearer {}", receiver.token()))?
            .header("x-siphon-timestamp", &timestamp)?
            .secret_header("x-siphon-signature", &signature)?;
        // The address passed `check_url` (just above), which is where a plain-http receiver on a private
        // network was allowed; this says so to the client, which would otherwise refuse a credential there.
        if receiver.url.starts_with("http://") {
            request = request.on_a_private_network();
        }
        https::send(
            request,
            Limits {
                deadline: self.policy.request_deadline,
                max_response_bytes: MAX_RESPONSE_BYTES,
            },
        )
        .await
    }
}

pub(crate) fn truncated(reason: &str) -> String {
    reason.chars().take(MAX_REASON).collect()
}

/// The start of a receiver's answer, for a reason: `: <text>` or nothing.
pub(crate) fn answer_text(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_ANSWER_IN_REASON)
        .collect();
    if text.trim().is_empty() {
        String::new()
    } else {
        format!(": {}", text.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_recordings::Format;

    fn facts() -> CallFacts {
        CallFacts {
            call_id: "6f1d0c52-0000-4000-8000-000000000001".to_owned(),
            sip_call_id: "abc@192.0.2.1".to_owned(),
            organisation: call_context::OrganisationContext {
                id: TenantId::new("6f1d0c52-0000-4000-8000-0000000000aa".to_owned()),
                external_ref: Some("CUST-0042".to_owned()),
                name: "Example".to_owned(),
                time_zone: "UTC".to_owned(),
                locale: None,
            },
            plan: Some(NumberPlan {
                country_code: "44".to_owned(),
                international_prefix: "00".to_owned(),
                national_prefix: "0".to_owned(),
                emergency_numbers: Vec::new(),
                premium_prefixes: Vec::new(),
                extension_digits: 6,
            }),
            direction: Some("inbound".to_owned()),
            caller_number: "02079460123".to_owned(),
            caller_name: "Ann Example".to_owned(),
            caller_withheld: Some(false),
            dialled_number: "+442079460100".to_owned(),
            trunk: Some(("t-1".to_owned(), Some("Carrier".to_owned()))),
            started_at: "2026-11-10T10:00:00Z".parse().expect("time"),
            answered_at: Some("2026-11-10T10:00:02Z".parse().expect("time")),
            ended_at: "2026-11-10T10:01:30Z".parse().expect("time"),
            ended_by: Some("bridged_party".to_owned()),
            outcome: json!({"outcome": "transferred", "to": "support", "mode": "cold"}),
            flow: Some(("f-1".to_owned(), Some("Main".to_owned()), 3)),
            voice_bots: vec![
                CallVoiceBot {
                    id: "b-1".to_owned(),
                    name: Some("First".to_owned()),
                    report: Some(siphon_pbx_flow::executor::BotReport::Finished),
                },
                CallVoiceBot {
                    id: "b-2".to_owned(),
                    name: Some("Second".to_owned()),
                    report: Some(siphon_pbx_flow::executor::BotReport::Transferred {
                        to: "support".to_owned(),
                        mode: "cold".to_owned(),
                    }),
                },
            ],
            siprec: None,
        }
    }

    fn part(position: i32) -> SentPart {
        SentPart {
            recording_id: format!("rec-{position}"),
            position,
            started_at: "2026-11-10T10:00:02Z".parse().expect("time"),
            duration_ms: 88_000,
            format: Format::OggOpus,
            channels: 2,
            audio: vec![1, 2, 3],
        }
    }

    #[test]
    fn a_call_this_pbx_recorded_says_so_and_carries_no_siprec_block() {
        let document = metadata(&facts(), &[part(1)], 1);
        assert_eq!(document["source"], "own");
        assert_eq!(document["siprec"], Value::Null);
    }

    #[test]
    fn a_siprec_session_says_so_and_names_who_is_on_which_side() {
        let session = json!({
            "session_id": "c2Vzc2lvbg==",
            "sip_session_ids": ["call-1@example.test"],
            "datamode": "complete",
            "participants": [
                {"participant_id": "p-a", "aor": "sip:+15550100001@example.test", "name": "Alice"},
                {"participant_id": "p-b", "aor": "sip:+15550100002@example.test", "name": null},
            ],
            "streams": [{"stream_id": "s-0", "label": "1", "media": "audio"}, {"stream_id": "s-1", "label": "2", "media": "audio"}],
            "participant_stream": [
                {"participant_id": "p-a", "send": ["s-0"], "recv": ["s-1"]},
                {"participant_id": "p-b", "send": ["s-1"], "recv": ["s-0"]},
            ],
        });
        let recorded = CallFacts {
            direction: None,
            outcome: json!({"outcome": crate::calls::SIPREC_OUTCOME}),
            flow: None,
            voice_bots: Vec::new(),
            trunk: None,
            siprec: Some(session),
            ..facts()
        };
        let document = metadata(&recorded, &[part(1)], 1);
        assert_eq!(document["source"], "siprec");
        assert_eq!(document["direction"], Value::Null);
        assert_eq!(document["outcome"]["kind"], "completed");
        assert_eq!(document["outcome"]["detail"], "siprec_recorded");
        assert_eq!(document["siprec"]["session_id"], "c2Vzc2lvbg==");
        let participants = document["siprec"]["participants"]
            .as_array()
            .expect("participants");
        assert_eq!(participants[0]["side"], "left");
        assert_eq!(participants[0]["name"], "Alice");
        assert_eq!(participants[1]["side"], "right");
        assert_eq!(participants[1]["name"], Value::Null);
        // Every field a receiver already reads is still there, unchanged in meaning.
        for field in [
            "version",
            "call_id",
            "caller",
            "called",
            "recordings",
            "complete",
        ] {
            assert!(document.get(field).is_some(), "{field}");
        }
    }

    #[test]
    fn the_metadata_carries_every_fact_the_receiver_needs() {
        let document = metadata(&facts(), &[part(1), part(2)], 2);
        assert_eq!(document["version"], 1);
        assert_eq!(document["organisation"]["external_ref"], "CUST-0042");
        assert_eq!(document["caller"]["number"], "+442079460123");
        assert_eq!(document["caller"]["national"], "02079460123");
        assert_eq!(document["caller"]["name"], "Ann Example");
        assert_eq!(document["caller"]["withheld"], false);
        assert_eq!(document["called"]["number"], "+442079460100");
        assert_eq!(document["trunk"]["name"], "Carrier");
        assert_eq!(document["started_at"], "2026-11-10T10:00:00Z");
        assert_eq!(document["answered_at"], "2026-11-10T10:00:02Z");
        assert_eq!(document["ended_at"], "2026-11-10T10:01:30Z");
        assert_eq!(document["duration_ms"], 90_000);
        assert_eq!(document["ended_by"], "bridged_party");
        assert_eq!(document["outcome"]["kind"], "transferred");
        assert_eq!(document["outcome"]["destination"], "support");
        assert_eq!(document["outcome"]["mode"], "cold");
        assert_eq!(
            document["flow"],
            json!({"id": "f-1", "name": "Main", "version": 3})
        );
        // The single `bot` is the last visit; the whole list is there too.
        assert_eq!(document["bot"]["name"], "Second");
        assert_eq!(document["bot"]["report"]["kind"], "transferred");
        assert_eq!(document["voice_bots"].as_array().map(Vec::len), Some(2));
        assert_eq!(document["recordings"][0]["field"], "audio_1");
        assert_eq!(document["recordings"][1]["field"], "audio_2");
        assert_eq!(document["recordings"][1]["format"], "ogg_opus");
        assert_eq!(document["recordings"][1]["channels"], 2);
        assert_eq!(document["complete"], true);
        assert_eq!(document["missing_recordings"], 0);
    }

    #[test]
    fn a_withheld_caller_has_no_number_and_no_name_and_a_visible_one_does() {
        let mut withheld = facts();
        withheld.caller_withheld = Some(true);
        let hidden = metadata(&withheld, &[part(1)], 1);
        assert_eq!(hidden["caller"]["number"], Value::Null);
        assert_eq!(hidden["caller"]["national"], Value::Null);
        assert_eq!(hidden["caller"]["name"], Value::Null);
        assert_eq!(hidden["caller"]["withheld"], true);
        // Positive control: the same call with the caller not withholding does carry them.
        let shown = metadata(&facts(), &[part(1)], 1);
        assert_eq!(shown["caller"]["number"], "+442079460123");
    }

    #[test]
    fn a_call_older_than_the_facts_reads_as_not_known_rather_than_as_a_default() {
        let mut old = facts();
        old.direction = None;
        old.caller_withheld = None;
        old.answered_at = None;
        old.ended_by = None;
        old.trunk = None;
        old.flow = None;
        old.voice_bots = Vec::new();
        let document = metadata(&old, &[part(1)], 1);
        for field in [
            "direction",
            "answered_at",
            "ended_by",
            "trunk",
            "flow",
            "bot",
        ] {
            assert_eq!(document[field], Value::Null, "{field}");
        }
        assert_eq!(document["caller"]["withheld"], Value::Null);
        assert_eq!(document["voice_bots"], json!([]));
    }

    #[test]
    fn an_upload_sent_with_fewer_parts_than_expected_says_so() {
        let document = metadata(&facts(), &[part(1)], 3);
        assert_eq!(document["complete"], false);
        assert_eq!(document["missing_recordings"], 2);
        assert_eq!(document["recordings"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn each_stored_outcome_reads_as_one_of_the_five_kinds() {
        let kind = |stored: Value| outcome(&stored)["kind"].as_str().map(str::to_owned);
        let cases = [
            (json!({"outcome": "answered", "by": "e"}), "completed"),
            (json!({"outcome": "caller_hung_up"}), "completed"),
            (json!({"outcome": "hung_up", "node": "n"}), "completed"),
            (json!({"outcome": "voicemail_left"}), "completed"),
            (
                json!({"outcome": "transferred", "to": "x", "mode": "warm"}),
                "transferred",
            ),
            (json!({"outcome": "rejected", "cause": "busy"}), "busy"),
            (
                json!({"outcome": "rejected", "cause": "not_allowed"}),
                "failed",
            ),
            (json!({"outcome": "relayed", "code": 486}), "busy"),
            (json!({"outcome": "relayed", "code": 480}), "no_answer"),
            (json!({"outcome": "relayed", "code": 503}), "failed"),
            (
                json!({"outcome": "flow_error", "message": "boom"}),
                "failed",
            ),
        ];
        for (stored, expected) in cases {
            assert_eq!(kind(stored.clone()).as_deref(), Some(expected), "{stored}");
        }
        assert_eq!(
            outcome(&json!({"outcome": "flow_error", "message": "boom"}))["reason"],
            "boom"
        );
    }

    #[test]
    fn the_form_has_the_metadata_first_then_one_named_part_per_recording() {
        let mut wav = part(2);
        wav.format = Format::Wav;
        let encoded = form(&facts(), vec![part(1), wav], 2).expect("form");
        assert!(
            encoded
                .content_type
                .starts_with("multipart/form-data; boundary=siphon-")
        );
        let text = String::from_utf8_lossy(&encoded.body);
        let metadata_at = text.find("name=\"metadata\"").expect("metadata");
        let first_at = text
            .find("name=\"audio_1\"; filename=\"rec-1.opus\"")
            .expect("audio_1");
        let second_at = text
            .find("name=\"audio_2\"; filename=\"rec-2.wav\"")
            .expect("audio_2");
        assert!(metadata_at < first_at && first_at < second_at);
        assert!(text.contains("Content-Type: audio/ogg\r\n"));
        assert!(text.contains("Content-Type: audio/wav\r\n"));
        assert!(text.contains("Content-Type: application/json\r\n"));
    }

    #[test]
    fn states_are_named_as_the_database_stores_them() {
        for state in [
            State::AwaitingRecordings,
            State::Due,
            State::Delivered,
            State::Dead,
        ] {
            assert_eq!(State::parse(state.as_str()).expect("parse"), state);
        }
        assert!(State::parse("sent").is_err());
    }
}
