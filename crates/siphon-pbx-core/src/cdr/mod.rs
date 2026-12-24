//! The call detail record: one frozen, immutable JSON record per call, in the shape a billing or mediation
//! system reads.
//!
//! [`build`] is the only place a record is made, from the call as the history reads it ([`Call`]), its
//! recordings and its organisation. It is pure: no I/O and no clock, so the webhook, the pull API, the
//! console and rating all read the same record, and each rule is a row of a table test (the rules module).
//!
//! **When it is made.** The transaction that writes a call also queues it (`enqueue`), due a settle
//! window after the call ended; [`crate::cdr_freeze`] then builds the record and stores it in `cdrs`, which
//! is why the settle window exists: legs another node adds ([`crate::calls::append_hop_legs`]) and the call
//! a voice bot places on the caller's behalf are written within seconds of the end, and the record must
//! hold them. After that nothing changes it, and it is kept by its own retention, not the call history's.
//!
//! **Time.** `duration_ms` is the call's whole length, `ended_at - started_at`. `billable_ms` is the time the
//! caller was connected, `ended_at - answered_at`, and 0 for a call that never was answered. "Answered" is the
//! moment the PBX answered the caller (a phone, a bot or a voicemail greeting alike), the same moment the call
//! history keeps as `answered_at`.
//!
//! **Legs.** A leg's own `ended_at` in the call history is the moment its outcome was reported, which for an
//! answered leg is when it answered. The record states what billing needs instead: an answered `ring`, `dial`
//! or `transfer` leg is up from that answer to the end of the call (the call's `ended_at`), so its
//! `billable_ms` runs to there; every other leg ends where its outcome was reported. A `consult` leg's own
//! duration is not known (a warm transfer's consult is a part of the call it is on, and the call's
//! `billable_ms` already counts it), so its `billable_ms` is 0.

mod rules;
mod store;

use serde::Serialize;
use siphon_pbx_flow::executor::QueueExit;

use crate::calls::{Call, CallDirection, EndedBy, Leg, LegKind};

pub use rules::{
    Disposition, Ending, Finish, HandledBy, HandlerKind, Handling, disposition, handled_by,
    leg_disposition,
};
pub(crate) use store::enqueue;
pub use store::{
    Cursor, INSERT_LOCK_KEY, MAX_PAGE, Order, Page, SETTLE, Scope, Stored, insert, page, page_in,
};

/// The version of the record's shape. A field may be added within a version; none is renamed, retyped or
/// given a new meaning without it moving.
pub const VERSION: u8 = 1;

/// The organisation a record is for, as it was when the record was frozen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Organisation {
    pub id: String,
    /// The reference the operator gave the organisation, for the system that bills it.
    pub external_ref: Option<String>,
    pub name: String,
}

/// The caller, as the call came in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Caller {
    pub number: String,
    pub name: String,
    /// Whether the caller withheld their identity. Null where the call history did not keep it.
    pub withheld: Option<bool>,
    /// The organisation's own extension that placed the call, when one of its phones did.
    pub extension: Option<String>,
}

/// Who the call was for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Callee {
    /// The number that was dialled.
    pub number: String,
    /// The extension that dealt with the call, when an extension did.
    pub extension: Option<String>,
}

/// The trunk the call used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Trunk {
    pub id: String,
    pub name: Option<String>,
}

/// How the call ended on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hangup {
    /// Who ended it: `caller`, `bridged_party`, `bot`, `flow` or `transfer`. Null where it is not known.
    pub by: Option<EndedBy>,
    pub sip_code: Option<u16>,
    pub reason: Option<String>,
}

/// The flow the call ended in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlowRef {
    pub id: String,
    pub version: i32,
    /// The last node the call's path names.
    pub last_step: Option<String>,
}

/// What a leg was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegType {
    /// A leg that rang one of the organisation's extensions.
    Ring,
    /// A leg that dialled a number outside (a carrier).
    Dial,
    /// The leg a desk phone's blind transfer sent the call to.
    Transfer,
    /// The leg a warm transfer's consult placed.
    Consult,
}

/// One leg the call placed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CdrLeg {
    /// Its place among the call's legs, from zero.
    pub position: usize,
    pub kind: LegType,
    /// The caller's number: every leg is placed on the caller's behalf.
    pub from: String,
    /// The extension it rang, else the number it dialled.
    pub to: String,
    pub extension: Option<String>,
    pub started_at: jiff::Timestamp,
    pub answered_at: Option<jiff::Timestamp>,
    pub ended_at: Option<jiff::Timestamp>,
    pub billable_ms: u64,
    pub disposition: Disposition,
    pub sip_code: Option<u16>,
    /// The caller ID the leg presented to the number it dialled: the number it asserted, or `withheld`.
    /// Left out of a leg that presented none, which is how a record frozen before this existed reads too:
    /// a field added within version 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presented_caller: Option<String>,
}

/// One queue the caller waited in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CdrQueue {
    pub id: String,
    /// The queue's name when the caller joined it. Null where it could not be read then.
    pub name: Option<String>,
    pub joined_at: jiff::Timestamp,
    pub left_at: jiff::Timestamp,
    /// How long the caller was in line: `left_at - joined_at`.
    pub wait_ms: u64,
    /// How the wait ended: `answered`, `abandoned`, `failed_over`, `broke_out` or `ended`.
    pub result: QueueExit,
}

/// A recording of the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordingRef {
    pub id: String,
}

/// The record.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cdr {
    pub version: u8,
    /// This record's own id, which a receiver dedupes on.
    pub cdr_id: String,
    pub call_id: String,
    /// The root call this one was placed on behalf of, when it was (a voice bot's callback).
    pub linked_call_id: Option<String>,
    /// The caller's own label for a call it placed through the API (`destination.external_ref`). Left out of
    /// the record of every other call, which is how a record frozen before this existed reads too: a field
    /// added within version 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    pub sip_call_id: String,
    pub organisation: Organisation,
    /// Null for a recording session, whose direction is not known.
    pub direction: Option<CallDirection>,
    pub dialled_number: String,
    pub caller: Caller,
    pub callee: Callee,
    pub trunk: Option<Trunk>,
    pub started_at: jiff::Timestamp,
    pub answered_at: Option<jiff::Timestamp>,
    pub ended_at: jiff::Timestamp,
    pub duration_ms: u64,
    pub billable_ms: u64,
    pub disposition: Disposition,
    pub hangup: Hangup,
    pub handled_by: HandledBy,
    /// Null for a call an auto-generated flow handled, which is not stored.
    pub flow: Option<FlowRef>,
    pub legs: Vec<CdrLeg>,
    /// The queues the caller waited in, in order. Left out of the record of a call that joined none, which is
    /// how a record frozen before this existed reads too: a field added within version 1.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub queues: Vec<CdrQueue>,
    /// The ids of the call's recordings; empty for a call that recorded nothing.
    pub recordings: Vec<RecordingRef>,
    pub node: Option<String>,
}

/// Milliseconds from `from` to `to`, 0 when `to` is not later.
fn span_ms(from: jiff::Timestamp, to: jiff::Timestamp) -> u64 {
    u64::try_from(to.as_millisecond() - from.as_millisecond()).unwrap_or(0)
}

/// The user part of a SIP or tel URI: what a person would call the number.
fn user_part(uri: &str) -> &str {
    let rest = uri
        .strip_prefix("sips:")
        .or_else(|| uri.strip_prefix("sip:"))
        .or_else(|| uri.strip_prefix("tel:"))
        .unwrap_or(uri);
    rest.split(['@', ';']).next().unwrap_or(rest)
}

fn cdr_leg(call: &Call, position: usize, leg: &Leg) -> CdrLeg {
    let answered = leg.outcome == "answered";
    let answered_at = answered.then_some(leg.ended_at).flatten();
    // An answered ring, dial or transfer leg is up until the call ends: see the module documentation.
    let up_until_the_call_ends = leg.kind != LegKind::Consult;
    let ended_at = match answered_at {
        Some(at) if up_until_the_call_ends => Some(call.ended_at.max(at)),
        _ => leg.ended_at,
    };
    let billable_ms = match (answered_at, ended_at) {
        (Some(from), Some(to)) if up_until_the_call_ends => span_ms(from, to),
        _ => 0,
    };
    CdrLeg {
        position,
        kind: match leg.kind {
            LegKind::Consult => LegType::Consult,
            LegKind::Transfer => LegType::Transfer,
            LegKind::Branch if leg.extension_number.is_some() => LegType::Ring,
            LegKind::Branch => LegType::Dial,
        },
        from: call.caller_number.clone(),
        to: leg
            .extension_number
            .clone()
            .unwrap_or_else(|| user_part(&leg.target).to_owned()),
        extension: leg.extension_number.clone(),
        started_at: leg.started_at,
        answered_at,
        ended_at,
        billable_ms,
        disposition: leg_disposition(&leg.outcome, leg.code),
        sip_code: leg.code,
        presented_caller: leg.presented_caller.clone(),
    }
}

/// Build the record of `call`.
///
/// `cdr_id` is the record's own id, chosen by whoever stores it (this function draws no randomness);
/// `recordings` are the ids of the call's recordings in order; `node` is the node that owned the call.
pub fn build(
    cdr_id: &str,
    call: &Call,
    recordings: &[String],
    organisation: &Organisation,
    node: Option<&str>,
) -> Cdr {
    let finish = Finish::read(&call.outcome);
    let ending = Ending {
        answered: call.answered_at.is_some(),
        ended_by: call.ended_by,
        final_code: call.final_code,
        hangup_sip_code: call.hangup_sip_code,
        hangup_reason: call.hangup_reason.as_deref(),
        finish: &finish,
        legs: call
            .legs
            .iter()
            .map(|leg| (leg.outcome.as_str(), leg.code))
            .collect(),
    };
    let last_bot = call
        .voice_bots
        .as_deref()
        .and_then(<[_]>::last)
        .map(|bot| (bot.id.as_str(), bot.name.as_deref()));
    let handled_by = handled_by(&Handling {
        finish: &finish,
        ended_by: call.ended_by,
        trace: &call.trace,
        voice_bot: last_bot,
        trunk: call
            .trunk_id
            .as_deref()
            .map(|id| (id, call.trunk_name.as_deref())),
    });
    let flow = rules::last_flow(&call.trace)
        .or_else(|| {
            call.flow_id
                .as_ref()
                .map(|id| (id.as_str().to_owned(), call.flow_version))
        })
        .map(|(id, version)| FlowRef {
            id,
            version,
            last_step: rules::last_step(&call.trace),
        });
    let callee_extension = (handled_by.kind == HandlerKind::Extension)
        .then(|| handled_by.id.clone())
        .flatten();
    Cdr {
        version: VERSION,
        cdr_id: cdr_id.to_owned(),
        call_id: call.id.clone(),
        linked_call_id: call.linked_call_id.clone(),
        external_ref: call.external_ref.clone(),
        sip_call_id: call.sip_call_id.clone(),
        organisation: organisation.clone(),
        direction: call.direction,
        dialled_number: call.dialled_number.clone(),
        caller: Caller {
            number: call.caller_number.clone(),
            name: call.caller_name.clone(),
            withheld: call.caller_withheld,
            extension: call.caller_extension.clone(),
        },
        callee: Callee {
            number: call.dialled_number.clone(),
            extension: callee_extension,
        },
        trunk: call.trunk_id.as_ref().map(|id| Trunk {
            id: id.clone(),
            name: call.trunk_name.clone(),
        }),
        started_at: call.started_at,
        answered_at: call.answered_at,
        ended_at: call.ended_at,
        duration_ms: span_ms(call.started_at, call.ended_at),
        billable_ms: call
            .answered_at
            .map_or(0, |answered| span_ms(answered, call.ended_at)),
        disposition: disposition(&ending),
        hangup: Hangup {
            by: call.ended_by,
            sip_code: call.hangup_sip_code,
            reason: call.hangup_reason.clone(),
        },
        handled_by,
        flow,
        legs: call
            .legs
            .iter()
            .enumerate()
            .map(|(position, leg)| cdr_leg(call, position, leg))
            .collect(),
        queues: rules::queue_waits(&call.trace)
            .into_iter()
            .map(|wait| {
                // A trace that stops in line is a call that ended there.
                let (left_at, result) = wait.left.unwrap_or((call.ended_at, QueueExit::Ended));
                CdrQueue {
                    id: wait.id,
                    name: wait.name,
                    joined_at: wait.joined_at,
                    left_at,
                    wait_ms: span_ms(wait.joined_at, left_at),
                    result,
                }
            })
            .collect(),
        recordings: recordings
            .iter()
            .map(|id| RecordingRef { id: id.clone() })
            .collect(),
        node: node.map(str::to_owned),
    }
}

#[cfg(test)]
mod tests;
