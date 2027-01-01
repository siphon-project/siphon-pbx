//! What happened to one call, as a program reads it: the steps the call went through, the same shape while the
//! call is up and after it.
//!
//! **Two readers of one source.** A call that is up is read from the snapshot its actor publishes
//! ([`LiveCall::steps`]); a call that is over from the trace its record stored. Both are
//! [`siphon_pbx_flow::path`]'s fold of the flow's trace, so a step means the same in either, and a call that
//! ends between two reads changes only its `state` and the end of its last step.

use jiff::Timestamp;
use serde::Serialize;
use siphon_pbx_flow::path::{self, CallStep, PathEvent, PathLine, StepTarget};

use crate::calls::Call;
use crate::live_call_registry::LiveCall;

/// Which call is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// By the SIP Call-ID of the caller's leg, which a voice bot's brief and a Prepare request carry.
    SipCallId(String),
    /// By the call's own id, the one the record is written under.
    CallId(String),
}

/// Whether the call is still up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    InProgress,
    Ended,
}

/// One call's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallHistory {
    /// The call's own id. Null for a call that is up and was never given one (an id could not be made for it),
    /// which has none until its record is written.
    pub call_id: Option<String>,
    pub sip_call_id: String,
    pub state: State,
    pub started_at: jiff::Timestamp,
    /// Null while the call is up.
    pub ended_at: Option<jiff::Timestamp>,
    /// Oldest first. The step the call is in has no `outcome`.
    pub steps: Vec<CallStep>,
}

impl CallHistory {
    /// A call that is up, from its actor's snapshot.
    pub fn of_live(call: LiveCall) -> Self {
        Self {
            call_id: call.call_id,
            sip_call_id: call.id,
            state: State::InProgress,
            started_at: call.started_at,
            ended_at: None,
            steps: call.steps,
        }
    }

    /// A call that is over, from its record.
    pub fn of_record(call: &Call) -> Self {
        let mut steps = steps_of_stored(&call.trace);
        // A finished call is in no step: one its trace left open (it carries no closing line, as a record that
        // was cut short does) ends with the call, so `outcome` is null only while the call is up.
        if let Some(open) = steps.last_mut().filter(|step| step.ended_at.is_none()) {
            open.ended_at = Some(call.ended_at);
            open.outcome.get_or_insert_with(|| "ended".to_owned());
        }
        Self {
            call_id: Some(call.id.clone()),
            sip_call_id: call.sip_call_id.clone(),
            state: State::Ended,
            started_at: call.started_at,
            ended_at: Some(call.ended_at),
            steps,
        }
    }
}

/// The steps of a call from the trace its record stored, which is the JSON [`siphon_pbx_flow::executor::TraceEntry`] serialises to. A
/// line that cannot be read (no time, no step) is left out rather than failing the whole history.
pub fn steps_of_stored(trace: &serde_json::Value) -> Vec<CallStep> {
    let Some(lines) = trace.as_array() else {
        return Vec::new();
    };
    // Read once so the lines can borrow from them.
    let targets: Vec<Option<StepTarget>> = lines
        .iter()
        .map(|line| {
            line.get("target")
                .and_then(|target| serde_json::from_value(target.clone()).ok())
        })
        .collect();
    path::steps_from(lines.iter().zip(&targets).filter_map(|(line, target)| {
        let text = |name: &str| line.get(name).and_then(serde_json::Value::as_str);
        let at = text("at")?.parse::<Timestamp>().ok()?;
        let event = match text("step")? {
            "entered" => PathEvent::Entered {
                block: text("block")?,
                target: target.as_ref(),
            },
            "left" => PathEvent::Left {
                port: text("port")?,
            },
            "connected" => PathEvent::Connected {
                extension: text("extension")?,
            },
            "connected_to_bot" => PathEvent::ConnectedToBot,
            "left_queue" => PathEvent::LeftQueue {
                result: serde_json::from_value(line.get("result")?.clone()).ok()?,
            },
            "finished" => PathEvent::Finished,
            _ => return None,
        };
        Some(PathLine {
            at,
            node: text("node"),
            event,
        })
    }))
}

impl LiveCall {
    /// Whether this is the call `lookup` names.
    pub fn is(&self, lookup: &Lookup) -> bool {
        match lookup {
            Lookup::SipCallId(id) => &self.id == id,
            Lookup::CallId(id) => self.call_id.as_deref() == Some(id.as_str()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TenantId;
    use crate::live_call_registry::TranslationState;

    fn live(id: &str, call_id: Option<&str>) -> LiveCall {
        LiveCall {
            id: id.to_owned(),
            tenant: TenantId::new("t"),
            node: "node".to_owned(),
            caller_number: String::new(),
            caller_name: String::new(),
            dialled_number: String::new(),
            caller_extension: None,
            direction: "inbound".to_owned(),
            flow_id: None,
            flow_name: String::new(),
            flow_version: 1,
            block: None,
            ringing: Vec::new(),
            connected_to: None,
            started_at: jiff::Timestamp::UNIX_EPOCH,
            answered_at: None,
            translation: TranslationState::Off,
            bot: None,
            call_id: call_id.map(str::to_owned),
            steps: Vec::new(),
        }
    }

    #[test]
    fn a_live_call_is_found_by_its_sip_call_id_and_by_its_own_id_and_by_nothing_else() {
        let call = live("sip-1", Some("0f0f0f0f-0000-4000-8000-000000000001"));
        assert!(call.is(&Lookup::SipCallId("sip-1".to_owned())));
        assert!(call.is(&Lookup::CallId(
            "0f0f0f0f-0000-4000-8000-000000000001".to_owned()
        )));
        assert!(!call.is(&Lookup::SipCallId("sip-2".to_owned())));
        assert!(!call.is(&Lookup::CallId("other".to_owned())));
        // A call that has no id of its own is never found by one, not even by an empty one.
        assert!(!live("sip-1", None).is(&Lookup::CallId(String::new())));
    }

    #[test]
    fn a_live_call_is_in_progress_with_no_end() {
        let history = CallHistory::of_live(live("sip-1", None));
        assert_eq!(history.state, State::InProgress);
        assert_eq!(history.ended_at, None);
        assert_eq!(history.call_id, None);
    }
}

#[cfg(test)]
mod stored_tests {
    use super::*;
    use jiff::Timestamp;
    use siphon_pbx_flow::path::StepKind;

    fn at(second: u32) -> String {
        format!("2026-12-01T10:00:{second:02}Z")
    }

    fn stamp(second: u32) -> Timestamp {
        at(second).parse().expect("a timestamp")
    }

    /// A trace as the record stores it: the JSON the executor's lines serialise to.
    fn stored() -> serde_json::Value {
        serde_json::json!([
            { "at": at(0), "node": "in", "step": "entered", "block": "inbound" },
            { "at": at(0), "node": "in", "step": "left", "port": "next", "reason": "call" },
            { "at": at(1), "node": "desk", "step": "entered", "block": "ring_extension",
              "target": { "kind": "extension", "extension": "201", "name": "Front desk" } },
            { "at": at(21), "node": "desk", "step": "left", "port": "no_answer", "reason": "rang out" },
            { "at": at(21), "node": "sales", "step": "entered", "block": "queue",
              "target": { "kind": "queue", "name": "Sales" } },
            { "at": at(21), "node": "sales", "step": "joined_queue", "queue": "q", "name": "Sales" },
            { "at": at(56), "node": "sales", "step": "left_queue", "queue": "q", "result": "failed_over" },
            { "at": at(56), "node": "sales", "step": "left", "port": "failover", "reason": "waited" },
            { "at": at(56), "node": "bot", "step": "entered", "block": "voice_bot",
              "target": { "kind": "voice_bot", "name": "Reception" } }
        ])
    }

    #[test]
    fn a_stored_trace_gives_each_step_its_kind_name_outcome_and_times() {
        let steps = steps_of_stored(&stored());
        assert_eq!(steps.len(), 3, "{steps:#?}");
        assert_eq!(steps[0].kind, StepKind::Extension);
        assert_eq!(steps[0].extension.as_deref(), Some("201"));
        assert_eq!(steps[0].name.as_deref(), Some("Front desk"));
        assert_eq!(steps[0].outcome.as_deref(), Some("no_answer"));
        assert_eq!(steps[0].started_at, stamp(1));
        assert_eq!(steps[0].ended_at, Some(stamp(21)));
        assert_eq!(steps[1].kind, StepKind::Queue);
        assert_eq!(steps[1].outcome.as_deref(), Some("failover"));
        assert_eq!(steps[1].ended_at, Some(stamp(56)));
        assert_eq!(steps[2].kind, StepKind::VoiceBot);
    }

    #[test]
    fn the_step_the_call_is_in_has_no_outcome_and_no_end() {
        let steps = steps_of_stored(&stored());
        assert_eq!(steps[2].outcome, None);
        assert_eq!(steps[2].ended_at, None);
        assert_eq!(steps[2].name.as_deref(), Some("Reception"));
    }

    #[test]
    fn blocks_that_only_route_are_not_steps() {
        let steps = steps_of_stored(&stored());
        assert!(
            steps
                .iter()
                .all(|step| step.name.as_deref() != Some("inbound"))
        );
        assert_eq!(steps.len(), 3);
    }

    #[test]
    fn a_ring_that_was_answered_is_answered_with_the_extension_that_took_it() {
        let trace = serde_json::json!([
            { "at": at(0), "node": "group", "step": "entered", "block": "ring_group",
              "target": { "kind": "ring_group", "name": "Support" } },
            { "at": at(7), "node": "group", "step": "connected", "extension": "203" }
        ]);
        let steps = steps_of_stored(&trace);
        assert_eq!(steps[0].kind, StepKind::RingGroup);
        assert_eq!(steps[0].outcome.as_deref(), Some("answered"));
        assert_eq!(steps[0].extension.as_deref(), Some("203"));
        assert_eq!(steps[0].ended_at, Some(stamp(7)));
    }

    #[test]
    fn a_queue_the_caller_left_by_hanging_up_is_abandoned() {
        let trace = serde_json::json!([
            { "at": at(0), "node": "q", "step": "entered", "block": "queue",
              "target": { "kind": "queue", "name": "Sales" } },
            { "at": at(9), "node": "q", "step": "left_queue", "queue": "q", "result": "abandoned" },
            { "at": at(9), "step": "finished", "outcome": { "outcome": "hung_up" } }
        ]);
        let steps = steps_of_stored(&trace);
        assert_eq!(steps[0].outcome.as_deref(), Some("abandoned"));
        assert_eq!(steps[0].ended_at, Some(stamp(9)));
    }

    #[test]
    fn a_caller_who_hangs_up_while_a_phone_rings_ends_that_step() {
        let trace = serde_json::json!([
            { "at": at(0), "node": "desk", "step": "entered", "block": "ring_extension",
              "target": { "kind": "extension", "extension": "201" } },
            { "at": at(4), "step": "finished", "outcome": { "outcome": "hung_up" } }
        ]);
        let steps = steps_of_stored(&trace);
        assert_eq!(steps[0].outcome.as_deref(), Some("ended"));
        assert_eq!(steps[0].ended_at, Some(stamp(4)));
    }

    #[test]
    fn an_extension_that_could_not_be_rung_is_a_step_left_by_unavailable() {
        let trace = serde_json::json!([
            { "at": at(0), "node": "desk", "step": "entered", "block": "ring_extension",
              "target": { "kind": "extension", "extension": "201", "name": "Front desk" } },
            { "at": at(0), "node": "desk", "step": "left", "port": "unavailable",
              "reason": "do not disturb" }
        ]);
        let steps = steps_of_stored(&trace);
        assert_eq!(steps[0].outcome.as_deref(), Some("unavailable"));
        assert_eq!(steps[0].started_at, steps[0].ended_at.expect("ended"));
    }

    #[test]
    fn a_trace_from_before_targets_were_written_still_gives_kinds_and_outcomes() {
        let trace = serde_json::json!([
            { "at": at(0), "node": "desk", "step": "entered", "block": "ring_extension" },
            { "at": at(20), "node": "desk", "step": "left", "port": "busy", "reason": "busy" },
            { "at": at(20), "node": "menu", "step": "entered", "block": "ivr_menu" }
        ]);
        let steps = steps_of_stored(&trace);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].kind, StepKind::Extension);
        assert_eq!(steps[0].extension, None);
        assert_eq!(steps[0].name, None);
        assert_eq!(steps[0].outcome.as_deref(), Some("busy"));
    }

    #[test]
    fn the_same_block_entered_twice_is_two_steps() {
        let trace = serde_json::json!([
            { "at": at(0), "node": "desk", "step": "entered", "block": "ring_extension" },
            { "at": at(5), "node": "desk", "step": "left", "port": "no_answer", "reason": "" },
            { "at": at(5), "node": "desk", "step": "entered", "block": "ring_extension" }
        ]);
        let steps = steps_of_stored(&trace);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].outcome.as_deref(), Some("no_answer"));
        assert_eq!(steps[1].outcome, None);
    }

    #[test]
    fn a_line_that_cannot_be_read_is_left_out_and_the_rest_is_kept() {
        let trace = serde_json::json!([
            { "node": "x", "step": "entered", "block": "ring_extension" },
            { "at": "not a time", "step": "entered", "block": "queue" },
            { "at": at(0), "node": "desk", "step": "entered", "block": "ring_extension" }
        ]);
        assert_eq!(steps_of_stored(&trace).len(), 1);
        assert!(steps_of_stored(&serde_json::json!({"not": "a list"})).is_empty());
    }
}

#[cfg(test)]
mod agreement_tests {
    use super::*;
    use siphon_pbx_flow::executor::{Outcome, QueueExit, Step, TraceEntry};
    use siphon_pbx_flow::ids::{ExtensionId, NodeId, PortId, QueueId};
    use siphon_pbx_flow::path::{StepKind, StepTarget, steps_of};

    fn line(second: i64, node: &str, step: Step) -> TraceEntry {
        TraceEntry {
            at: jiff::Timestamp::from_second(1_800_000_000 + second).expect("a time"),
            node: Some(NodeId::from(node)),
            step,
        }
    }

    fn entered(block: &'static str, kind: StepKind, extension: Option<&str>, name: &str) -> Step {
        Step::Entered {
            block,
            target: Some(StepTarget {
                kind,
                extension: extension.map(str::to_owned),
                name: Some(name.to_owned()),
            }),
        }
    }

    /// A call that rang a desk, waited in a queue and was handed to a bot, then ended: every kind of line the
    /// steps read, as the executor writes them.
    fn trace() -> Vec<TraceEntry> {
        vec![
            line(
                0,
                "desk",
                entered(
                    "ring_extension",
                    StepKind::Extension,
                    Some("201"),
                    "Front desk",
                ),
            ),
            line(
                20,
                "desk",
                Step::Left {
                    port: PortId::from("no_answer"),
                    reason: "rang out".to_owned(),
                },
            ),
            line(
                20,
                "sales",
                entered("queue", StepKind::Queue, None, "Sales"),
            ),
            line(
                20,
                "sales",
                Step::JoinedQueue {
                    queue: QueueId::from("sales"),
                    name: Some("Sales".to_owned()),
                },
            ),
            line(
                40,
                "sales",
                Step::LeftQueue {
                    queue: QueueId::from("sales"),
                    result: QueueExit::FailedOver,
                },
            ),
            line(
                40,
                "sales",
                Step::Left {
                    port: PortId::from("failover"),
                    reason: "waited".to_owned(),
                },
            ),
            line(
                40,
                "bot",
                entered("voice_bot", StepKind::VoiceBot, None, "Reception"),
            ),
            line(
                50,
                "group",
                Step::Connected {
                    extension: ExtensionId::from("203"),
                },
            ),
            line(
                60,
                "bot",
                Step::Finished {
                    outcome: Outcome::HungUp {
                        node: NodeId::from("bot"),
                    },
                },
            ),
        ]
    }

    #[test]
    fn the_live_reader_and_the_stored_reader_give_the_same_steps_for_the_same_trace() {
        let trace = trace();
        let stored = serde_json::to_value(&trace).expect("the trace as a record keeps it");
        let live = steps_of(&trace);
        assert_eq!(live.len(), 3, "{live:#?}");
        assert_eq!(live, steps_of_stored(&stored));
        assert_eq!(live[0].outcome.as_deref(), Some("no_answer"));
        assert_eq!(live[1].outcome.as_deref(), Some("failover"));
        // A `Connected` line of another block does not touch the bot's step; the call ending does.
        assert_eq!(live[2].outcome.as_deref(), Some("ended"));
    }

    #[test]
    fn while_the_call_is_in_the_step_it_has_no_outcome_in_either_reader() {
        let mut trace = trace();
        trace.truncate(7);
        let stored = serde_json::to_value(&trace).expect("json");
        for steps in [steps_of(&trace), steps_of_stored(&stored)] {
            assert_eq!(steps.len(), 3);
            assert_eq!(steps[2].outcome, None);
            assert_eq!(steps[2].ended_at, None);
        }
    }
}
