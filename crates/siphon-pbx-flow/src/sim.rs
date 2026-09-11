//! Runs a flow against a scripted caller on a logical clock.
//!
//! The simulator plays the backend's part: it takes the executor's commands, decides what the world
//! does in response (a prompt takes its length to play, a phone answers after a few seconds or is
//! busy, the caller presses 1 at 4.8 s), and feeds the resulting events back in time order. Nothing
//! reads the wall clock, so the same scenario always produces the same trace: that is what makes a
//! flow's test cases, and the editor's "what happens if" answers, trustworthy.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::directory::Directory;
use crate::executor::{CallExecutor, CallInfo, Command, Event, Outcome, TimerId, TraceEntry};
use crate::ids::{ExtensionId, MailboxId, PromptId, ScheduleId, ToggleId};
use crate::model::Flow;
use crate::schedule::{Schedule, ScheduleOverride};

/// How long the simulated beep before a voicemail recording lasts.
pub const BEEP_MS: u64 = 500;
/// How long a simulated call may last before the caller is assumed to give up.
pub const DEFAULT_MAX_CALL_MS: u64 = 60 * 60 * 1000;

/// Errors that stop a simulation from producing a result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SimulationError {
    /// The flow plays a prompt the directory does not know, so its length is unknown.
    #[error("prompt {0} is not in the announcement library")]
    UnknownPrompt(PromptId),
    /// A time in the scenario is outside the representable range.
    #[error("a scenario time is out of range")]
    TimeOutOfRange,
    /// The executor was left waiting with nothing scheduled to wake it. A bug, never a flow problem.
    #[error("the call stalled: nothing left to happen and the flow has not finished")]
    Stalled,
}

/// What a phone does when it rings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneState {
    /// Registered and free. Rings; answers after `answer_after_ms` if that is set.
    Available,
    /// On another call.
    Busy,
    /// Not registered, or on do-not-disturb.
    Unavailable,
}

/// A simulated extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phone {
    pub state: PhoneState,
    /// When an available phone picks up; `None` means it rings until the flow gives up.
    #[serde(default)]
    pub answer_after_ms: Option<u64>,
}

/// A key the caller presses, at a time counted from the start of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyPress {
    pub at_ms: u64,
    pub key: char,
}

/// Everything the simulated world does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// When the call arrives.
    pub start: Timestamp,
    pub caller_number: String,
    #[serde(default)]
    pub caller_name: String,
    pub dialled_number: String,
    #[serde(default)]
    pub keys: Vec<KeyPress>,
    /// Extensions not listed here cannot be reached.
    #[serde(default)]
    pub phones: BTreeMap<ExtensionId, Phone>,
    /// When the caller gives up, counted from the start of the call.
    #[serde(default)]
    pub caller_hangs_up_at_ms: Option<u64>,
    #[serde(default = "default_max_call_ms")]
    pub max_call_ms: u64,
}

fn default_max_call_ms() -> u64 {
    DEFAULT_MAX_CALL_MS
}

/// A command the executor issued, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimedCommand {
    pub at: Timestamp,
    #[serde(flatten)]
    pub command: Command,
}

/// The result of a simulated call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Simulation {
    pub trace: Vec<TraceEntry>,
    pub outcome: Outcome,
    pub commands: Vec<TimedCommand>,
    pub ended_at: Timestamp,
}

impl Simulation {
    /// The ids of the nodes the call entered, in order, one entry per visit.
    pub fn path(&self) -> Vec<&str> {
        self.trace
            .iter()
            .filter(|entry| matches!(entry.step, crate::executor::Step::Entered { .. }))
            .filter_map(|entry| entry.node.as_ref().map(|node| node.as_str()))
            .collect()
    }
}

/// Things scheduled to happen, each tagged with the generation it belongs to so a stopped prompt or
/// a cancelled ring cannot deliver a stale event.
#[derive(Debug, Clone)]
enum Pending {
    Key(char),
    PlaybackFinished { generation: u64 },
    RingAnswered { by: ExtensionId, generation: u64 },
    RingBusy { generation: u64 },
    RingUnavailable { generation: u64 },
    Timer(TimerId),
    RecordingFinished { generation: u64, started: Timestamp },
    CallerHangsUp,
}

struct World<'scenario> {
    scenario: &'scenario Scenario,
    queue: BTreeMap<(Timestamp, u64), Pending>,
    sequence: u64,
    playback: u64,
    ring: u64,
    recording: u64,
    recording_started: Option<Timestamp>,
    cancelled_timers: BTreeSet<TimerId>,
}

impl<'scenario> World<'scenario> {
    fn at(&self, offset_ms: u64) -> Result<Timestamp, SimulationError> {
        offset(self.scenario.start, offset_ms)
    }

    fn schedule(&mut self, at: Timestamp, pending: Pending) {
        self.sequence += 1;
        self.queue.insert((at, self.sequence), pending);
    }

    fn apply(
        &mut self,
        now: Timestamp,
        commands: &[Command],
        directory: &dyn Directory,
    ) -> Result<(), SimulationError> {
        for command in commands {
            match command {
                Command::Answer | Command::Hangup { .. } => {}
                Command::CancelRing => self.ring += 1,
                Command::Play { prompt } => {
                    let duration = directory
                        .prompt_duration_ms(prompt)
                        .ok_or_else(|| SimulationError::UnknownPrompt(prompt.clone()))?;
                    self.playback += 1;
                    let generation = self.playback;
                    self.schedule(
                        offset(now, duration)?,
                        Pending::PlaybackFinished { generation },
                    );
                }
                Command::PlayTone { .. } => {
                    self.playback += 1;
                    let generation = self.playback;
                    self.schedule(
                        offset(now, BEEP_MS)?,
                        Pending::PlaybackFinished { generation },
                    );
                }
                Command::StopPlayback => self.playback += 1,
                Command::Ring { targets } => self.ring_targets(now, targets)?,
                Command::Record { max_secs, .. } => {
                    self.recording += 1;
                    let generation = self.recording;
                    self.recording_started = Some(now);
                    let end = offset(now, u64::from(*max_secs) * 1000)?;
                    self.schedule(
                        end,
                        Pending::RecordingFinished {
                            generation,
                            started: now,
                        },
                    );
                }
                Command::StopRecording => {
                    if let Some(started) = self.recording_started {
                        self.recording += 1;
                        let generation = self.recording;
                        self.schedule(
                            now,
                            Pending::RecordingFinished {
                                generation,
                                started,
                            },
                        );
                    }
                }
                Command::StartTimer { timer, after_ms } => {
                    self.schedule(offset(now, *after_ms)?, Pending::Timer(*timer));
                }
                Command::CancelTimer { timer } => {
                    self.cancelled_timers.insert(*timer);
                }
            }
        }
        Ok(())
    }

    /// Decide what ringing these targets leads to. The first available phone to answer wins; if no
    /// phone can ring at all, the group is busy (someone was there) or unreachable. Phones that ring
    /// without answering leave the outcome to the executor's own timer.
    fn ring_targets(
        &mut self,
        now: Timestamp,
        targets: &[ExtensionId],
    ) -> Result<(), SimulationError> {
        self.ring += 1;
        let generation = self.ring;
        let mut first_answer: Option<(u64, &ExtensionId)> = None;
        let mut anyone_rings = false;
        let mut anyone_busy = false;
        for target in targets {
            match self.scenario.phones.get(target) {
                Some(Phone {
                    state: PhoneState::Available,
                    answer_after_ms,
                }) => {
                    anyone_rings = true;
                    if let Some(after) = answer_after_ms
                        && first_answer.is_none_or(|(best, _)| *after < best)
                    {
                        first_answer = Some((*after, target));
                    }
                }
                Some(Phone {
                    state: PhoneState::Busy,
                    ..
                }) => anyone_busy = true,
                Some(Phone {
                    state: PhoneState::Unavailable,
                    ..
                })
                | None => {}
            }
        }
        if let Some((after, by)) = first_answer {
            let by = by.clone();
            self.schedule(
                offset(now, after)?,
                Pending::RingAnswered { by, generation },
            );
        } else if !anyone_rings {
            let pending = if anyone_busy {
                Pending::RingBusy { generation }
            } else {
                Pending::RingUnavailable { generation }
            };
            self.schedule(now, pending);
        }
        Ok(())
    }

    /// The next event still worth delivering, dropping stale ones.
    fn next_event(&mut self) -> Option<(Timestamp, Event)> {
        while let Some(((at, _), pending)) = self.queue.pop_first() {
            let event = match pending {
                Pending::Key(key) => Some(Event::Digit { key }),
                Pending::PlaybackFinished { generation } => {
                    (generation == self.playback).then_some(Event::PlaybackFinished)
                }
                Pending::RingAnswered { by, generation } => {
                    (generation == self.ring).then_some(Event::RingAnswered { by })
                }
                Pending::RingBusy { generation } => {
                    (generation == self.ring).then_some(Event::RingBusy)
                }
                Pending::RingUnavailable { generation } => {
                    (generation == self.ring).then_some(Event::RingUnavailable)
                }
                Pending::Timer(timer) => {
                    (!self.cancelled_timers.contains(&timer)).then_some(Event::TimerFired { timer })
                }
                Pending::RecordingFinished {
                    generation,
                    started,
                } => (generation == self.recording).then(|| Event::RecordingFinished {
                    duration_ms: at
                        .duration_since(started)
                        .as_millis()
                        .try_into()
                        .unwrap_or(0),
                }),
                Pending::CallerHangsUp => Some(Event::CallerHungUp),
            };
            if let Some(event) = event {
                return Some((at, event));
            }
        }
        None
    }
}

fn offset(from: Timestamp, milliseconds: u64) -> Result<Timestamp, SimulationError> {
    let milliseconds = i64::try_from(milliseconds).map_err(|_| SimulationError::TimeOutOfRange)?;
    from.checked_add(SignedDuration::from_millis(milliseconds))
        .map_err(|_| SimulationError::TimeOutOfRange)
}

/// The directory as the scenario sees it: extension availability follows the scenario's phones, so
/// an extension-status block and a ring agree about who is there.
struct ScenarioDirectory<'a> {
    inner: &'a dyn Directory,
    phones: &'a BTreeMap<ExtensionId, Phone>,
}

impl Directory for ScenarioDirectory<'_> {
    fn has_extension(&self, extension: &ExtensionId) -> bool {
        self.inner.has_extension(extension)
    }

    fn extension_available(&self, extension: &ExtensionId) -> bool {
        self.phones
            .get(extension)
            .is_some_and(|phone| phone.state == PhoneState::Available)
    }

    fn prompt_duration_ms(&self, prompt: &PromptId) -> Option<u64> {
        self.inner.prompt_duration_ms(prompt)
    }

    fn has_mailbox(&self, mailbox: &MailboxId) -> bool {
        self.inner.has_mailbox(mailbox)
    }

    fn mailbox_greeting(&self, mailbox: &MailboxId) -> Option<PromptId> {
        self.inner.mailbox_greeting(mailbox)
    }

    fn mailbox_max_secs(&self, mailbox: &MailboxId) -> u32 {
        self.inner.mailbox_max_secs(mailbox)
    }

    fn schedule(&self, schedule: &ScheduleId) -> Option<&Schedule> {
        self.inner.schedule(schedule)
    }

    fn schedule_override(&self, schedule: &ScheduleId) -> Option<ScheduleOverride> {
        self.inner.schedule_override(schedule)
    }

    fn has_toggle(&self, toggle: &ToggleId) -> bool {
        self.inner.has_toggle(toggle)
    }

    fn toggle_on(&self, toggle: &ToggleId) -> bool {
        self.inner.toggle_on(toggle)
    }
}

/// Run `flow` against `scenario`.
pub fn simulate(
    flow: Arc<Flow>,
    directory: &dyn Directory,
    scenario: &Scenario,
) -> Result<Simulation, SimulationError> {
    let directory = ScenarioDirectory {
        inner: directory,
        phones: &scenario.phones,
    };
    let mut world = World {
        scenario,
        queue: BTreeMap::new(),
        sequence: 0,
        playback: 0,
        ring: 0,
        recording: 0,
        recording_started: None,
        cancelled_timers: BTreeSet::new(),
    };
    for press in &scenario.keys {
        let at = world.at(press.at_ms)?;
        world.schedule(at, Pending::Key(press.key));
    }
    let give_up_at_ms = scenario
        .caller_hangs_up_at_ms
        .map_or(scenario.max_call_ms, |at| at.min(scenario.max_call_ms));
    let give_up_at = world.at(give_up_at_ms)?;
    world.schedule(give_up_at, Pending::CallerHangsUp);

    let call = CallInfo {
        caller_number: scenario.caller_number.clone(),
        caller_name: scenario.caller_name.clone(),
        dialled_number: scenario.dialled_number.clone(),
    };
    let (mut executor, commands) = CallExecutor::start(flow, call, scenario.start, &directory);
    let mut log: Vec<TimedCommand> = Vec::new();
    let mut now = scenario.start;
    world.apply(now, &commands, &directory)?;
    log.extend(
        commands
            .into_iter()
            .map(|command| TimedCommand { at: now, command }),
    );

    loop {
        let connected = matches!(executor.outcome(), Some(Outcome::Answered { .. }));
        if executor.is_finished() || connected {
            break;
        }
        let Some((at, event)) = world.next_event() else {
            return Err(SimulationError::Stalled);
        };
        now = at;
        let commands = executor.handle(now, event, &directory);
        world.apply(now, &commands, &directory)?;
        log.extend(
            commands
                .into_iter()
                .map(|command| TimedCommand { at: now, command }),
        );
    }

    let outcome = executor
        .outcome()
        .cloned()
        .ok_or(SimulationError::Stalled)?;
    Ok(Simulation {
        trace: executor.trace().to_vec(),
        outcome,
        commands: log,
        ended_at: now,
    })
}
