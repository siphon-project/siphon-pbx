//! The two derivations a CDR makes that the call row does not hold as a word of its own: how the call
//! ended for billing purposes ([`Disposition`]) and who dealt with it ([`HandlerKind`]). Both are pure
//! functions over the call's stored facts, so each rule is a row of a table test.
//!
//! The stored outcome and trace are read as JSON, as the call history keeps them: an outcome or step a later
//! release adds reads as unknown and falls to the plain rule, never to an error, so a record written by an
//! older release still freezes.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use siphon_pbx_flow::executor::QueueExit;

use crate::calls::EndedBy;

/// How a call, or one of its legs, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// Someone was connected to the caller: the PBX answered the caller (a phone, a bot, a voicemail greeting).
    Answered,
    /// Rung and not picked up: the ring ran out, or a leg ended `408` or `480`.
    NoAnswer,
    /// Refused as busy: `486` or `600`, or every leg that rang was refused so.
    Busy,
    /// Anything else that did not connect: a refusal that is not busy, an unroutable number, a flow error.
    Failed,
    /// The caller gave up before anyone answered and before the PBX had refused the call.
    Cancelled,
}

/// What the stored outcome says, one variant per [`siphon_pbx_flow::executor::Outcome`] and one for
/// everything this release does not know (a recording session, an outcome a newer release writes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    Answered { by: String },
    DialledOut,
    VoicemailLeft { mailbox: String },
    NoMessageLeft { mailbox: String },
    HungUp,
    Rejected { cause: String },
    AnonymousRejected,
    Relayed { code: u16 },
    CallerHungUp,
    FlowError,
    Transferred,
    Other,
}

impl Finish {
    /// Read the outcome JSON a call row keeps.
    pub fn read(outcome: &Value) -> Self {
        let text = |field: &str| {
            outcome
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        match outcome.get("outcome").and_then(Value::as_str) {
            Some("answered") => Self::Answered { by: text("by") },
            Some("dialled_out") => Self::DialledOut,
            Some("voicemail_left") => Self::VoicemailLeft {
                mailbox: text("mailbox"),
            },
            Some("no_message_left") => Self::NoMessageLeft {
                mailbox: text("mailbox"),
            },
            Some("hung_up") => Self::HungUp,
            Some("rejected") => Self::Rejected {
                cause: text("cause"),
            },
            Some("anonymous_rejected") => Self::AnonymousRejected,
            Some("relayed") => match outcome
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|code| u16::try_from(code).ok())
            {
                Some(code) => Self::Relayed { code },
                None => Self::Other,
            },
            Some("caller_hung_up") => Self::CallerHungUp,
            Some("flow_error") => Self::FlowError,
            Some("transferred") => Self::Transferred,
            _ => Self::Other,
        }
    }
}

/// What [`disposition`] needs of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ending<'a> {
    /// The PBX answered the caller.
    pub answered: bool,
    pub ended_by: Option<EndedBy>,
    /// The final response the PBX sent the caller.
    pub final_code: Option<u16>,
    /// The status siphon-sip reported on the call's end.
    pub hangup_sip_code: Option<u16>,
    pub hangup_reason: Option<&'a str>,
    pub finish: &'a Finish,
    /// Each leg the call placed: its stored outcome and response code.
    pub legs: Vec<(&'a str, Option<u16>)>,
}

/// The status a rejection by the flow answers the caller with: [`siphon_pbx_flow::model::RejectCause::status_code`],
/// read from the stored cause because the stored outcome is JSON.
fn reject_code(cause: &str) -> Option<u16> {
    match cause {
        "busy" => Some(486),
        "not_allowed" => Some(403),
        "unknown_number" => Some(404),
        _ => None,
    }
}

fn is_busy(code: u16) -> bool {
    matches!(code, 486 | 600)
}

fn is_unanswered(code: u16) -> bool {
    matches!(code, 408 | 480)
}

/// How the call ended, by the first rule that applies.
///
/// 1. **answered**: the PBX answered the caller (`answered_at` is set). Whoever then hung up, and however the
///    call was handled (a phone, a bot, a voicemail greeting), it was connected.
///
/// From here the call never connected:
///
/// 2. **cancelled**: the caller hung up (siphon-sip's CANCEL, or the flow's own `caller hung up`) and the PBX
///    had sent no final response of its own.
/// 3. By the status that ended it: the final response the PBX sent, else the status the flow's refusal or a
///    relayed carrier answer carries, else siphon-sip's own: `486` and `600` are **busy**; `408` and `480` are
///    **no_answer**; `487` is **cancelled** when the caller ended it, **no_answer** when a ring ran out (a leg
///    timed out, or siphon-sip names a timeout), otherwise **failed**; any other status is **failed**.
/// 4. With no status at all, by the legs: every leg that rang was refused `486` or `600` is **busy**; a leg
///    that rang out, or a ring timeout siphon-sip names, is **no_answer**.
/// 5. Otherwise **failed**.
pub fn disposition(ending: &Ending<'_>) -> Disposition {
    if ending.answered {
        return Disposition::Answered;
    }
    let caller_left =
        ending.ended_by == Some(EndedBy::Caller) || *ending.finish == Finish::CallerHungUp;
    if caller_left && ending.final_code.is_none() {
        return Disposition::Cancelled;
    }
    let ring_ran_out = ending.legs.iter().any(|(outcome, _)| *outcome == "timeout")
        || ending
            .hangup_reason
            .is_some_and(|reason| reason.to_ascii_lowercase().contains("timeout"));
    let code = ending
        .final_code
        .or(match ending.finish {
            Finish::Relayed { code } => Some(*code),
            Finish::Rejected { cause } => reject_code(cause),
            _ => None,
        })
        .or(ending.hangup_sip_code);
    match code {
        Some(code) if is_busy(code) => Disposition::Busy,
        Some(code) if is_unanswered(code) => Disposition::NoAnswer,
        Some(487) if ending.ended_by == Some(EndedBy::Caller) => Disposition::Cancelled,
        Some(487) if ring_ran_out => Disposition::NoAnswer,
        Some(_) => Disposition::Failed,
        None => {
            let every_leg_busy = !ending.legs.is_empty()
                && ending
                    .legs
                    .iter()
                    .all(|(outcome, code)| *outcome == "rejected" && code.is_some_and(is_busy));
            if every_leg_busy {
                Disposition::Busy
            } else if ring_ran_out {
                Disposition::NoAnswer
            } else {
                Disposition::Failed
            }
        }
    }
}

/// How one leg ended, from its stored outcome and response code: answered; rejected `486` or `600` is busy,
/// `408` or `480` no answer, any other refusal failed; a leg that rang out is no answer; a cancelled leg, and
/// one still ringing when the call ended, is cancelled; one that never reached the wire, or ended for a reason
/// this release does not know, failed.
pub fn leg_disposition(outcome: &str, code: Option<u16>) -> Disposition {
    match outcome {
        "answered" => Disposition::Answered,
        "rejected" => match code {
            Some(code) if is_busy(code) => Disposition::Busy,
            Some(code) if is_unanswered(code) => Disposition::NoAnswer,
            _ => Disposition::Failed,
        },
        "timeout" => Disposition::NoAnswer,
        "cancelled" | "ringing" => Disposition::Cancelled,
        _ => Disposition::Failed,
    }
}

/// Who dealt with the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HandlerKind {
    /// A voice bot had the caller.
    VoiceBot,
    /// An extension's phone answered.
    Extension,
    /// A ring group's members were rung (and one answered, or none did).
    RingGroup,
    /// The caller waited in a queue (and an agent answered, or none did).
    Queue,
    /// The caller reached a mailbox.
    Voicemail,
    /// The call left through a trunk to the outside.
    External,
    /// The flow itself ended the call: an announcement, a refusal, a menu, an error.
    Flow,
}

/// Who dealt with the call, and which one, where that is known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HandledBy {
    pub kind: HandlerKind,
    /// The extension number, the mailbox, the voice bot, or the flow node of the ring group or queue block.
    pub id: Option<String>,
    pub name: Option<String>,
}

impl HandledBy {
    fn of(kind: HandlerKind, id: Option<String>, name: Option<String>) -> Self {
        Self { kind, id, name }
    }
}

/// What [`handled_by`] needs of a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handling<'a> {
    pub finish: &'a Finish,
    pub ended_by: Option<EndedBy>,
    /// The call's trace, as stored.
    pub trace: &'a Value,
    /// The last voice bot the call was handed to, with its name when it had one, or `None` for no bot.
    pub voice_bot: Option<(&'a str, Option<&'a str>)>,
    pub trunk: Option<(&'a str, Option<&'a str>)>,
}

/// The block the call last entered, with its node: the trace's `entered` lines say which block type the
/// call sat in, which is how a ring group, a queue and a lone extension tell apart (the outcome says only
/// who answered).
fn last_entered(trace: &Value) -> Option<(&str, Option<&str>)> {
    trace
        .as_array()?
        .iter()
        .rev()
        .find(|line| line.get("step").and_then(Value::as_str) == Some("entered"))
        .and_then(|line| {
            Some((
                line.get("block")?.as_str()?,
                line.get("node").and_then(Value::as_str),
            ))
        })
}

/// The last block of a kind that rings or holds the caller that the call entered, however many blocks it
/// entered after it that only decide.
fn last_handling_block(trace: &Value) -> Option<(&str, Option<&str>)> {
    trace
        .as_array()?
        .iter()
        .rev()
        .filter(|line| line.get("step").and_then(Value::as_str) == Some("entered"))
        .filter_map(|line| {
            Some((
                line.get("block")?.as_str()?,
                line.get("node").and_then(Value::as_str),
            ))
        })
        .find(|(block, _)| {
            matches!(
                *block,
                "ring_group" | "queue" | "ring_extension" | "pick_up" | "dial_out"
            )
        })
}

/// Who dealt with the call, by the first rule that applies.
///
/// 1. **voicemail**: the caller left a message or reached the mailbox (`id` the mailbox).
/// 2. **voice_bot**: a voice bot's transfer took the caller (`id`, `name` the last bot the call was handed to).
/// 3. **external**: the call left through a trunk, or a carrier's refusal was relayed (`id`, `name` the trunk when
///    the call names one).
/// 4. **extension**, **ring_group** or **queue**: somebody answered. The block the call last entered among those that
///    ring or hold the caller says which: a ring group (`id` its node in the flow) or a queue (`id` its node), else the
///    answering extension (`id` its number).
/// 5. Nobody answered. By the block the call is last in, which is where it stopped: a voice bot (or the bot ending
///    it) is **voice_bot**, a mailbox is **voicemail**, a ring group, queue or dial-out is the matching kind (a
///    ring extension has no known number: **extension** with no id), anything else, a refusal or an error, is
///    **flow**.
pub fn handled_by(handling: &Handling<'_>) -> HandledBy {
    let bot = || {
        handling.voice_bot.map(|(id, name)| {
            HandledBy::of(
                HandlerKind::VoiceBot,
                Some(id.to_owned()),
                name.map(str::to_owned),
            )
        })
    };
    let external = || {
        HandledBy::of(
            HandlerKind::External,
            handling.trunk.map(|(id, _)| id.to_owned()),
            handling.trunk.and_then(|(_, name)| name).map(str::to_owned),
        )
    };
    let flow = || HandledBy::of(HandlerKind::Flow, None, None);
    match handling.finish {
        Finish::VoicemailLeft { mailbox } | Finish::NoMessageLeft { mailbox } => {
            HandledBy::of(HandlerKind::Voicemail, Some(mailbox.clone()), None)
        }
        Finish::Transferred => bot().unwrap_or_else(flow),
        Finish::DialledOut | Finish::Relayed { .. } => external(),
        Finish::Answered { by } => match last_handling_block(handling.trace) {
            Some(("ring_group", node)) => {
                HandledBy::of(HandlerKind::RingGroup, node.map(str::to_owned), None)
            }
            Some(("queue", node)) => {
                HandledBy::of(HandlerKind::Queue, node.map(str::to_owned), None)
            }
            _ => HandledBy::of(HandlerKind::Extension, Some(by.clone()), None),
        },
        Finish::HungUp
        | Finish::Rejected { .. }
        | Finish::AnonymousRejected
        | Finish::CallerHungUp
        | Finish::FlowError
        | Finish::Other => {
            let last = last_entered(handling.trace);
            if handling.voice_bot.is_some()
                && (handling.ended_by == Some(EndedBy::Bot)
                    || matches!(last, Some(("voice_bot" | "voice_menu", _))))
            {
                return bot().unwrap_or_else(flow);
            }
            match last {
                Some(("voicemail", _)) => HandledBy::of(HandlerKind::Voicemail, None, None),
                Some(("ring_group", node)) => {
                    HandledBy::of(HandlerKind::RingGroup, node.map(str::to_owned), None)
                }
                Some(("queue", node)) => {
                    HandledBy::of(HandlerKind::Queue, node.map(str::to_owned), None)
                }
                Some(("ring_extension", _)) => HandledBy::of(HandlerKind::Extension, None, None),
                Some(("dial_out", _)) => external(),
                _ => flow(),
            }
        }
    }
}

/// The last node the call's trace names: where the flow stopped.
pub fn last_step(trace: &Value) -> Option<String> {
    trace
        .as_array()?
        .iter()
        .rev()
        .find_map(|line| line.get("node").and_then(Value::as_str))
        .map(str::to_owned)
}

/// One queue the call waited in, as the trace's two lines about it say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueWait {
    pub id: String,
    pub name: Option<String>,
    pub joined_at: jiff::Timestamp,
    /// When the wait ended and how. `None` for a trace that stops while the caller is still in line.
    pub left: Option<(jiff::Timestamp, QueueExit)>,
}

/// The queues the call waited in, in order: none for a call that joined none, and for a trace stored before a
/// call's queues were written to it.
pub fn queue_waits(trace: &Value) -> Vec<QueueWait> {
    let mut waits: Vec<QueueWait> = Vec::new();
    for line in trace.as_array().into_iter().flatten() {
        let text = |key: &str| line.get(key).and_then(Value::as_str);
        let Some(at) = text("at").and_then(|at| at.parse::<jiff::Timestamp>().ok()) else {
            continue;
        };
        match (text("step"), text("queue")) {
            (Some("joined_queue"), Some(queue)) => waits.push(QueueWait {
                id: queue.to_owned(),
                name: text("name").map(str::to_owned),
                joined_at: at,
                left: None,
            }),
            (Some("left_queue"), Some(queue)) => {
                let result = line
                    .get("result")
                    .and_then(|result| QueueExit::deserialize(result).ok())
                    .unwrap_or(QueueExit::Ended);
                if let Some(wait) = waits
                    .last_mut()
                    .filter(|wait| wait.id == queue && wait.left.is_none())
                {
                    wait.left = Some((at, result));
                }
            }
            _ => {}
        }
    }
    waits
}

/// The flow and version the call ended in: the last hand-over the trace names, else `None` so the caller
/// falls back to the flow the call entered.
pub fn last_flow(trace: &Value) -> Option<(String, i32)> {
    trace
        .as_array()?
        .iter()
        .rev()
        .find(|line| line.get("step").and_then(Value::as_str) == Some("entered_flow"))
        .and_then(|line| {
            Some((
                line.get("flow")?.as_str()?.to_owned(),
                i32::try_from(line.get("version")?.as_i64()?).ok()?,
            ))
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ending<'a>(finish: &'a Finish) -> Ending<'a> {
        Ending {
            answered: false,
            ended_by: None,
            final_code: None,
            hangup_sip_code: None,
            hangup_reason: None,
            finish,
            legs: Vec::new(),
        }
    }

    #[test]
    fn every_outcome_the_flow_writes_reads_back_as_its_own_variant() {
        let table = [
            (
                json!({"outcome": "answered", "by": "101"}),
                Finish::Answered { by: "101".into() },
            ),
            (
                json!({"outcome": "dialled_out", "number": "+15550100"}),
                Finish::DialledOut,
            ),
            (
                json!({"outcome": "voicemail_left", "mailbox": "mb", "duration_ms": 4}),
                Finish::VoicemailLeft {
                    mailbox: "mb".into(),
                },
            ),
            (
                json!({"outcome": "no_message_left", "mailbox": "mb"}),
                Finish::NoMessageLeft {
                    mailbox: "mb".into(),
                },
            ),
            (json!({"outcome": "hung_up", "node": "n"}), Finish::HungUp),
            (
                json!({"outcome": "rejected", "node": "n", "cause": "busy"}),
                Finish::Rejected {
                    cause: "busy".into(),
                },
            ),
            (
                json!({"outcome": "anonymous_rejected", "node": "n", "extension": "101"}),
                Finish::AnonymousRejected,
            ),
            (
                json!({"outcome": "relayed", "number": "+1", "code": 503}),
                Finish::Relayed { code: 503 },
            ),
            (json!({"outcome": "caller_hung_up"}), Finish::CallerHungUp),
            (
                json!({"outcome": "flow_error", "message": "x"}),
                Finish::FlowError,
            ),
            (
                json!({"outcome": "transferred", "to": "a", "mode": "cold"}),
                Finish::Transferred,
            ),
            (json!({"outcome": "siprec_recorded"}), Finish::Other),
            (json!({"outcome": "a_newer_one"}), Finish::Other),
            (json!({"outcome": "relayed", "number": "+1"}), Finish::Other),
            (json!(null), Finish::Other),
        ];
        for (stored, expected) in table {
            assert_eq!(Finish::read(&stored), expected, "{stored}");
        }
    }

    #[test]
    fn disposition_follows_the_documented_rules_in_order() {
        let hung = Finish::HungUp;
        let caller = Finish::CallerHungUp;
        let flow_error = Finish::FlowError;
        let busy_reject = Finish::Rejected {
            cause: "busy".into(),
        };
        let forbidden = Finish::Rejected {
            cause: "not_allowed".into(),
        };
        let relayed = Finish::Relayed { code: 486 };
        let relayed_other = Finish::Relayed { code: 503 };
        type Change = fn(&mut Ending<'_>);
        let table: Vec<(&str, &Finish, Change, Disposition)> = vec![
            (
                "answered",
                &hung,
                |e| e.answered = true,
                Disposition::Answered,
            ),
            (
                "answered wins over a later caller hangup and a code",
                &caller,
                |e| {
                    e.answered = true;
                    e.ended_by = Some(EndedBy::Caller);
                    e.hangup_sip_code = Some(486);
                },
                Disposition::Answered,
            ),
            (
                "caller hung up before any answer",
                &hung,
                |e| e.ended_by = Some(EndedBy::Caller),
                Disposition::Cancelled,
            ),
            (
                "flow says the caller hung up",
                &caller,
                |_| {},
                Disposition::Cancelled,
            ),
            (
                "caller cancel carrying 487",
                &hung,
                |e| {
                    e.ended_by = Some(EndedBy::Caller);
                    e.hangup_sip_code = Some(487);
                },
                Disposition::Cancelled,
            ),
            (
                "the PBX refused busy before the caller left",
                &busy_reject,
                |e| {
                    e.ended_by = Some(EndedBy::Caller);
                    e.final_code = Some(486);
                },
                Disposition::Busy,
            ),
            (
                "final 486",
                &hung,
                |e| e.final_code = Some(486),
                Disposition::Busy,
            ),
            (
                "final 600",
                &hung,
                |e| e.final_code = Some(600),
                Disposition::Busy,
            ),
            (
                "hangup 486",
                &hung,
                |e| e.hangup_sip_code = Some(486),
                Disposition::Busy,
            ),
            (
                "reject cause busy without a code",
                &busy_reject,
                |_| {},
                Disposition::Busy,
            ),
            ("relayed 486", &relayed, |_| {}, Disposition::Busy),
            (
                "final 408",
                &hung,
                |e| e.final_code = Some(408),
                Disposition::NoAnswer,
            ),
            (
                "final 480",
                &hung,
                |e| e.final_code = Some(480),
                Disposition::NoAnswer,
            ),
            (
                "hangup 408",
                &hung,
                |e| e.hangup_sip_code = Some(408),
                Disposition::NoAnswer,
            ),
            (
                "487 after a ring timeout",
                &hung,
                |e| {
                    e.final_code = Some(487);
                    e.legs = vec![("timeout", None)];
                },
                Disposition::NoAnswer,
            ),
            (
                "487 from a named ring timeout",
                &hung,
                |e| {
                    e.final_code = Some(487);
                    e.hangup_reason = Some("Ring Timeout");
                },
                Disposition::NoAnswer,
            ),
            (
                "487 with nothing explaining it",
                &hung,
                |e| e.final_code = Some(487),
                Disposition::Failed,
            ),
            (
                "final 404",
                &hung,
                |e| e.final_code = Some(404),
                Disposition::Failed,
            ),
            (
                "final 503",
                &hung,
                |e| e.final_code = Some(503),
                Disposition::Failed,
            ),
            (
                "reject not allowed",
                &forbidden,
                |_| {},
                Disposition::Failed,
            ),
            ("relayed 503", &relayed_other, |_| {}, Disposition::Failed),
            ("flow error", &flow_error, |_| {}, Disposition::Failed),
            (
                "every leg refused busy",
                &hung,
                |e| e.legs = vec![("rejected", Some(486)), ("rejected", Some(600))],
                Disposition::Busy,
            ),
            (
                "one leg busy and one not",
                &hung,
                |e| e.legs = vec![("rejected", Some(486)), ("rejected", Some(404))],
                Disposition::Failed,
            ),
            (
                "a leg rang out",
                &hung,
                |e| e.legs = vec![("rejected", Some(486)), ("timeout", None)],
                Disposition::NoAnswer,
            ),
            (
                "ring timeout named with no legs",
                &hung,
                |e| e.hangup_reason = Some("ring timeout"),
                Disposition::NoAnswer,
            ),
            ("nothing says anything", &hung, |_| {}, Disposition::Failed),
        ];
        for (name, finish, change, expected) in table {
            let mut subject = ending(finish);
            change(&mut subject);
            assert_eq!(disposition(&subject), expected, "{name}");
        }
    }

    #[test]
    fn a_leg_disposition_follows_its_outcome_and_response() {
        let table = [
            ("answered", None, Disposition::Answered),
            ("answered", Some(200), Disposition::Answered),
            ("rejected", Some(486), Disposition::Busy),
            ("rejected", Some(600), Disposition::Busy),
            ("rejected", Some(408), Disposition::NoAnswer),
            ("rejected", Some(480), Disposition::NoAnswer),
            ("rejected", Some(404), Disposition::Failed),
            ("rejected", None, Disposition::Failed),
            ("timeout", None, Disposition::NoAnswer),
            ("cancelled", Some(487), Disposition::Cancelled),
            ("ringing", None, Disposition::Cancelled),
            ("unsent", None, Disposition::Failed),
            ("other", None, Disposition::Failed),
            ("something-new", None, Disposition::Failed),
        ];
        for (outcome, code, expected) in table {
            assert_eq!(
                leg_disposition(outcome, code),
                expected,
                "{outcome} {code:?}"
            );
        }
    }

    fn trace(blocks: &[(&str, &str)]) -> Value {
        Value::Array(
            blocks
                .iter()
                .map(|(block, node)| {
                    json!({"at": "2026-01-01T00:00:00Z", "node": node, "step": "entered", "block": block})
                })
                .collect(),
        )
    }

    fn handling<'a>(finish: &'a Finish, trace: &'a Value) -> Handling<'a> {
        Handling {
            finish,
            ended_by: None,
            trace,
            voice_bot: None,
            trunk: None,
        }
    }

    fn handler(subject: &Handling<'_>) -> (HandlerKind, Option<String>, Option<String>) {
        let found = handled_by(subject);
        (found.kind, found.id, found.name)
    }

    #[test]
    fn handled_by_names_who_dealt_with_the_call_for_every_outcome() {
        let ring_group = trace(&[("inbound", "in"), ("ring_group", "rg")]);
        let queue = trace(&[("inbound", "in"), ("queue", "q")]);
        let single = trace(&[("inbound", "in"), ("ring_extension", "re")]);
        let after_ring = trace(&[("inbound", "in"), ("ring_group", "rg"), ("reject", "no")]);
        let bot_trace = trace(&[("inbound", "in"), ("voice_bot", "vb")]);
        let menu_trace = trace(&[("inbound", "in"), ("voice_menu", "vm")]);
        let mailbox_trace = trace(&[("inbound", "in"), ("voicemail", "mb")]);
        let dial_trace = trace(&[("inbound", "in"), ("dial_out", "d")]);
        let announce = trace(&[("inbound", "in"), ("announcement", "a"), ("hang_up", "h")]);
        let none = json!([]);
        let bot = Some(("bot-1", Some("Front desk")));

        let answered = Finish::Answered { by: "101".into() };
        assert_eq!(
            handler(&handling(&answered, &ring_group)),
            (HandlerKind::RingGroup, Some("rg".into()), None)
        );
        assert_eq!(
            handler(&handling(&answered, &queue)),
            (HandlerKind::Queue, Some("q".into()), None)
        );
        assert_eq!(
            handler(&handling(&answered, &single)),
            (HandlerKind::Extension, Some("101".into()), None)
        );
        // An extension answering through a divert or a pick-up, with no ring block, is the extension.
        assert_eq!(
            handler(&handling(&answered, &none)),
            (HandlerKind::Extension, Some("101".into()), None)
        );

        let left = Finish::VoicemailLeft {
            mailbox: "mb".into(),
        };
        assert_eq!(
            handler(&handling(&left, &mailbox_trace)),
            (HandlerKind::Voicemail, Some("mb".into()), None)
        );
        let empty = Finish::NoMessageLeft {
            mailbox: "mb".into(),
        };
        assert_eq!(
            handler(&handling(&empty, &mailbox_trace)),
            (HandlerKind::Voicemail, Some("mb".into()), None)
        );

        let transferred = Finish::Transferred;
        let mut with_bot = handling(&transferred, &bot_trace);
        with_bot.voice_bot = bot;
        assert_eq!(
            handler(&with_bot),
            (
                HandlerKind::VoiceBot,
                Some("bot-1".into()),
                Some("Front desk".into())
            )
        );
        // A transfer with no bot on record has no bot to name: the flow.
        assert_eq!(
            handler(&handling(&transferred, &none)),
            (HandlerKind::Flow, None, None)
        );

        let dialled = Finish::DialledOut;
        let mut out = handling(&dialled, &dial_trace);
        out.trunk = Some(("trunk-1", Some("Carrier A")));
        assert_eq!(
            handler(&out),
            (
                HandlerKind::External,
                Some("trunk-1".into()),
                Some("Carrier A".into())
            )
        );
        let relayed = Finish::Relayed { code: 503 };
        assert_eq!(
            handler(&handling(&relayed, &dial_trace)),
            (HandlerKind::External, None, None)
        );

        let hung = Finish::HungUp;
        let mut after_bot = handling(&hung, &bot_trace);
        after_bot.voice_bot = bot;
        assert_eq!(handler(&after_bot).0, HandlerKind::VoiceBot);
        let mut after_menu = handling(&hung, &menu_trace);
        after_menu.voice_bot = bot;
        assert_eq!(handler(&after_menu).0, HandlerKind::VoiceBot);
        // The bot's own hangup, with the hang-up block entered after it.
        let mut bot_ended = handling(&hung, &announce);
        bot_ended.voice_bot = bot;
        bot_ended.ended_by = Some(EndedBy::Bot);
        assert_eq!(handler(&bot_ended).0, HandlerKind::VoiceBot);
        // Control: the same trace with no bot visit is the flow.
        assert_eq!(handler(&handling(&hung, &announce)).0, HandlerKind::Flow);

        let caller = Finish::CallerHungUp;
        assert_eq!(
            handler(&handling(&caller, &ring_group)),
            (HandlerKind::RingGroup, Some("rg".into()), None)
        );
        assert_eq!(
            handler(&handling(&caller, &queue)),
            (HandlerKind::Queue, Some("q".into()), None)
        );
        assert_eq!(
            handler(&handling(&caller, &single)),
            (HandlerKind::Extension, None, None)
        );
        assert_eq!(
            handler(&handling(&caller, &mailbox_trace)),
            (HandlerKind::Voicemail, None, None)
        );
        assert_eq!(
            handler(&handling(&caller, &dial_trace)).0,
            HandlerKind::External
        );

        let rejected = Finish::Rejected {
            cause: "busy".into(),
        };
        assert_eq!(
            handler(&handling(&rejected, &after_ring)).0,
            HandlerKind::Flow
        );
        let anonymous = Finish::AnonymousRejected;
        assert_eq!(handler(&handling(&anonymous, &none)).0, HandlerKind::Flow);
        let error = Finish::FlowError;
        assert_eq!(handler(&handling(&error, &none)).0, HandlerKind::Flow);
        let other = Finish::Other;
        assert_eq!(handler(&handling(&other, &none)).0, HandlerKind::Flow);
    }

    #[test]
    fn the_last_step_and_flow_come_from_the_end_of_the_trace() {
        let trace = json!([
            {"at": "t", "node": "in", "step": "entered", "block": "inbound"},
            {"at": "t", "step": "entered_flow", "flow": "f1", "version": 1},
            {"at": "t", "node": "x", "step": "entered", "block": "announcement"},
            {"at": "t", "step": "entered_flow", "flow": "f2", "version": 7},
            {"at": "t", "node": "y", "step": "left", "port": "p", "reason": "r"},
            {"at": "t", "step": "note", "text": "n"}
        ]);
        assert_eq!(last_step(&trace), Some("y".to_owned()));
        assert_eq!(last_flow(&trace), Some(("f2".to_owned(), 7)));
        assert_eq!(last_step(&json!([])), None);
        assert_eq!(last_flow(&json!([])), None);
        assert_eq!(last_step(&json!(null)), None);
    }
}
