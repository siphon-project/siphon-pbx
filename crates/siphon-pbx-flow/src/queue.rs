//! Call queues: callers wait in line, agents are offered the caller at the front.
//!
//! A queue is shared by every call waiting in it, so it is not part of a call's own executor. The
//! [`QueueEngine`] is a state machine like the executor: no clock, no I/O, timestamped inputs in,
//! [`QueueAction`]s out. The runtime routes an action to the call or the agents it names; the
//! simulator does the same against scripted phones.
//!
//! Only the caller at the front of the line is offered to agents (first come, first served). Which
//! agents are offered follows the queue's strategy, within the best priority tier that has anyone
//! free: priority 1 agents take calls before priority 2 agents are tried at all.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::directory::{Directory, ExtensionState};
use crate::ids::{ExtensionId, PromptId, QueueId};
use crate::model::Reference;

/// Which free agents are offered the caller at the front of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStrategy {
    /// Every free agent at once; the first to answer takes the call.
    RingAll,
    /// The first free agent in member order.
    Linear,
    /// The free agent whose last queue call ended longest ago.
    LeastRecent,
    /// The free agent who has answered the fewest queue calls.
    FewestCalls,
}

/// An agent in a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueMember {
    pub extension: ExtensionId,
    /// 1 is offered first; higher numbers only when nobody at a lower number is free.
    pub priority: u8,
    /// A dynamic member takes calls only while logged in to the queue; a static one always does.
    #[serde(default)]
    pub dynamic: bool,
}

/// What a waiting caller hears between hold music.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueAnnouncements {
    pub every_secs: u32,
    /// Tell the caller their place in line.
    #[serde(default)]
    pub position: bool,
    /// A prompt played each time, after the position if both are set.
    #[serde(default)]
    pub prompt: Option<PromptId>,
}

/// A queue as configured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueSettings {
    pub name: String,
    pub strategy: QueueStrategy,
    /// How long a caller waits before the failover route.
    pub max_wait_secs: u32,
    /// Let a caller join while nobody staffs the queue.
    pub join_when_empty: bool,
    /// Send waiting callers to failover when the last agent leaves.
    pub leave_when_empty: bool,
    #[serde(default)]
    pub hold_music: Option<PromptId>,
    #[serde(default)]
    pub announcements: Option<QueueAnnouncements>,
    /// How long an agent's phone rings for one offer.
    pub agent_ring_secs: u16,
    /// How long an agent who did not answer is left alone before being offered again.
    pub agent_retry_secs: u16,
    /// How long an agent is left alone after a queue call ends.
    pub wrap_up_secs: u16,
    pub members: Vec<QueueMember>,
}

impl QueueSettings {
    /// Everything outside the queue its settings name: members, then hold music and the
    /// announcement prompt.
    pub fn references(&self) -> Vec<Reference<'_>> {
        self.members
            .iter()
            .map(|member| Reference::Extension(&member.extension))
            .chain(self.hold_music.as_ref().map(Reference::Prompt))
            .chain(
                self.announcements
                    .as_ref()
                    .and_then(|announcements| announcements.prompt.as_ref())
                    .map(Reference::Prompt),
            )
            .collect()
    }
}

/// Whether a caller could join the queue now: it lets callers join while nobody staffs it, or someone does (a
/// member logged in, if their membership is dynamic, and registered).
///
/// The answer a queue gives at the door, asked without a call in it, so a caller can be refused before they are
/// taken off whatever has them. It cannot see an agent who is only busy on another queue call (that is the
/// running queue's own state), so it can refuse a queue the live one would admit; never the other way round
/// except for a race the live queue answers with its failover.
pub fn admits(id: &QueueId, settings: &QueueSettings, directory: &dyn Directory) -> bool {
    settings.join_when_empty
        || settings.members.iter().any(|member| {
            (!member.dynamic || directory.queue_member_logged_in(id, &member.extension))
                && is_reachable(directory, &member.extension)
        })
}

fn is_reachable(directory: &dyn Directory, extension: &ExtensionId) -> bool {
    agent_state(directory, extension) != ExtensionState::Unavailable
}

/// The runtime's handle for one call in a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct CallKey(pub u64);

/// A timer the queue engine asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct QueueTimerId(pub u64);

/// Why a caller leaves the queue through its failover route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailoverReason {
    /// Waited the queue's maximum.
    MaxWait,
    /// Nobody staffs the queue.
    Empty,
}

impl std::fmt::Display for FailoverReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::MaxWait => "waited the maximum time",
            Self::Empty => "nobody is staffing the queue",
        })
    }
}

/// What the queue engine asks the runtime to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum QueueAction {
    /// Start looping hold music to a waiting caller.
    StartHoldMusic {
        call: CallKey,
        prompt: PromptId,
    },
    /// Interrupt the hold music with an announcement, then resume it.
    Announce {
        call: CallKey,
        #[serde(skip_serializing_if = "Option::is_none")]
        position: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt: Option<PromptId>,
    },
    /// Ring these agents for this caller. The first to answer is reported back; the others stop.
    Offer {
        call: CallKey,
        agents: Vec<ExtensionId>,
    },
    /// Stop ringing agents for this caller.
    CancelOffer {
        call: CallKey,
    },
    /// Connect the caller to the agent who answered.
    Connect {
        call: CallKey,
        agent: ExtensionId,
    },
    /// The caller leaves through the queue block's failover route.
    Failover {
        call: CallKey,
        reason: FailoverReason,
    },
    StartTimer {
        timer: QueueTimerId,
        after_ms: u64,
    },
    CancelTimer {
        timer: QueueTimerId,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerPurpose {
    MaxWait(CallKey),
    Announce(CallKey),
    OfferTimeout(CallKey),
    Recheck,
}

#[derive(Debug)]
struct Waiter {
    call: CallKey,
    max_wait: QueueTimerId,
    announce: Option<QueueTimerId>,
    offer: Option<Offer>,
}

#[derive(Debug)]
struct Offer {
    agents: Vec<ExtensionId>,
    timer: QueueTimerId,
}

#[derive(Debug, Default)]
struct Agent {
    last_call_ended: Option<Timestamp>,
    calls_answered: u32,
    talking_to: Option<CallKey>,
    offered_to: Option<CallKey>,
    wrap_up_until: Option<Timestamp>,
    retry_until: Option<Timestamp>,
}

/// One queue's line and agents.
#[derive(Debug)]
pub struct QueueEngine {
    id: QueueId,
    settings: QueueSettings,
    waiting: Vec<Waiter>,
    agents: BTreeMap<ExtensionId, Agent>,
    timers: BTreeMap<QueueTimerId, TimerPurpose>,
    recheck: Option<QueueTimerId>,
    next_timer: u64,
}

impl QueueEngine {
    /// An empty queue.
    pub fn new(id: QueueId, settings: QueueSettings) -> Self {
        let agents = settings
            .members
            .iter()
            .map(|member| (member.extension.clone(), Agent::default()))
            .collect();
        Self {
            id,
            settings,
            waiting: Vec::new(),
            agents,
            timers: BTreeMap::new(),
            recheck: None,
            next_timer: 0,
        }
    }

    /// The queue's settings.
    pub fn settings(&self) -> &QueueSettings {
        &self.settings
    }

    /// Callers waiting, front of the line first.
    pub fn waiting(&self) -> Vec<CallKey> {
        self.waiting.iter().map(|waiter| waiter.call).collect()
    }

    /// A caller arrives.
    pub fn join(
        &mut self,
        call: CallKey,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        if !self.settings.join_when_empty && !self.staffed(directory) {
            out.push(QueueAction::Failover {
                call,
                reason: FailoverReason::Empty,
            });
            return out;
        }
        if let Some(prompt) = self.settings.hold_music.clone() {
            out.push(QueueAction::StartHoldMusic { call, prompt });
        }
        let max_wait = self.start_timer(
            u64::from(self.settings.max_wait_secs) * 1000,
            TimerPurpose::MaxWait(call),
            &mut out,
        );
        let announce = self
            .settings
            .announcements
            .as_ref()
            .map(|announcements| u64::from(announcements.every_secs) * 1000)
            .map(|every_ms| self.start_timer(every_ms, TimerPurpose::Announce(call), &mut out));
        self.waiting.push(Waiter {
            call,
            max_wait,
            announce,
            offer: None,
        });
        self.dispatch(now, directory, &mut out);
        out
    }

    /// A caller leaves on their own (hung up, pressed the breakout key).
    pub fn leave(
        &mut self,
        call: CallKey,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        self.remove_waiter(call, &mut out);
        self.dispatch(now, directory, &mut out);
        out
    }

    /// One of the offered agents answered.
    pub fn offer_answered(
        &mut self,
        call: CallKey,
        agent: ExtensionId,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        let offered = self
            .waiting
            .iter()
            .find(|waiter| waiter.call == call)
            .and_then(|waiter| waiter.offer.as_ref())
            .is_some_and(|offer| offer.agents.contains(&agent));
        if !offered {
            return out;
        }
        self.remove_waiter(call, &mut out);
        // `remove_waiter` cancelled the offer for everyone; the one who answered is now talking.
        out.retain(|action| !matches!(action, QueueAction::CancelOffer { call: cancelled } if *cancelled == call));
        if let Some(state) = self.agents.get_mut(&agent) {
            state.talking_to = Some(call);
            state.calls_answered += 1;
        }
        out.push(QueueAction::Connect { call, agent });
        self.dispatch(now, directory, &mut out);
        out
    }

    /// The offer for `call` ended with nobody answering: every offered agent was busy or could not
    /// be reached. Either way they rest for the retry pause and the next agents are tried.
    pub fn offer_failed(
        &mut self,
        call: CallKey,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        if let Some(offer) = self.take_offer(call) {
            self.cancel_timer(offer.timer, &mut out);
            self.rest_agents(&offer.agents, now);
        }
        self.dispatch(now, directory, &mut out);
        out
    }

    /// An agent's queue call ended; wrap-up starts.
    pub fn agent_call_ended(
        &mut self,
        agent: &ExtensionId,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        let wrap_up = seconds(self.settings.wrap_up_secs);
        if let Some(state) = self.agents.get_mut(agent) {
            state.talking_to = None;
            state.last_call_ended = Some(now);
            state.wrap_up_until = now.checked_add(wrap_up).ok();
        }
        self.dispatch(now, directory, &mut out);
        out
    }

    /// Agents logged in or out, registered or dropped: look at the line again.
    pub fn agents_changed(
        &mut self,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        self.dispatch(now, directory, &mut out);
        out
    }

    /// A timer fired.
    pub fn timer_fired(
        &mut self,
        timer: QueueTimerId,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        let Some(purpose) = self.timers.remove(&timer) else {
            return out;
        };
        match purpose {
            TimerPurpose::MaxWait(call) => {
                self.remove_waiter(call, &mut out);
                out.push(QueueAction::Failover {
                    call,
                    reason: FailoverReason::MaxWait,
                });
            }
            TimerPurpose::Announce(call) => {
                if let Some(position) = self.waiting.iter().position(|waiter| waiter.call == call)
                    && let Some(announcements) = self.settings.announcements.clone()
                {
                    out.push(QueueAction::Announce {
                        call,
                        position: announcements.position.then_some(position + 1),
                        prompt: announcements.prompt.clone(),
                    });
                    let next = self.start_timer(
                        u64::from(announcements.every_secs) * 1000,
                        TimerPurpose::Announce(call),
                        &mut out,
                    );
                    if let Some(waiter) = self.waiting.get_mut(position) {
                        waiter.announce = Some(next);
                    }
                }
            }
            TimerPurpose::OfferTimeout(call) => {
                if let Some(offer) = self.take_offer(call) {
                    out.push(QueueAction::CancelOffer { call });
                    self.rest_agents(&offer.agents, now);
                }
            }
            TimerPurpose::Recheck => self.recheck = None,
        }
        self.dispatch(now, directory, &mut out);
        out
    }

    // ── the line ────────────────────────────────────────────────────────────────────────────────

    /// Offer the front of the line to whoever is free, send everyone to failover if the queue has
    /// emptied and is meant to, and wake up when a resting agent becomes free.
    fn dispatch(&mut self, now: Timestamp, directory: &dyn Directory, out: &mut Vec<QueueAction>) {
        if self.settings.leave_when_empty && !self.waiting.is_empty() && !self.staffed(directory) {
            for call in self.waiting() {
                self.remove_waiter(call, out);
                out.push(QueueAction::Failover {
                    call,
                    reason: FailoverReason::Empty,
                });
            }
            return;
        }
        let Some(front) = self.waiting.first() else {
            return;
        };
        if front.offer.is_some() {
            return;
        }
        let call = front.call;
        let agents = self.choose(now, directory);
        if agents.is_empty() {
            self.schedule_recheck(now, directory, out);
            return;
        }
        for agent in &agents {
            if let Some(state) = self.agents.get_mut(agent) {
                state.offered_to = Some(call);
            }
        }
        let timer = self.start_timer(
            u64::from(self.settings.agent_ring_secs) * 1000,
            TimerPurpose::OfferTimeout(call),
            out,
        );
        out.push(QueueAction::Offer {
            call,
            agents: agents.clone(),
        });
        if let Some(front) = self.waiting.first_mut() {
            front.offer = Some(Offer { agents, timer });
        }
    }

    /// The agents to offer the front caller, per the strategy, within the best free priority tier.
    fn choose(&self, now: Timestamp, directory: &dyn Directory) -> Vec<ExtensionId> {
        let free: Vec<&QueueMember> = self
            .settings
            .members
            .iter()
            .filter(|member| self.is_free(member, now, directory))
            .collect();
        let Some(best) = free.iter().map(|member| member.priority).min() else {
            return Vec::new();
        };
        let tier: Vec<&QueueMember> = free
            .into_iter()
            .filter(|member| member.priority == best)
            .collect();
        let agent = |member: &QueueMember| self.agents.get(&member.extension);
        let pick = match self.settings.strategy {
            QueueStrategy::RingAll => {
                return tier.iter().map(|member| member.extension.clone()).collect();
            }
            QueueStrategy::Linear => tier.first().copied(),
            QueueStrategy::LeastRecent => tier
                .iter()
                .copied()
                .min_by_key(|member| agent(member).and_then(|state| state.last_call_ended)),
            QueueStrategy::FewestCalls => tier
                .iter()
                .copied()
                .min_by_key(|member| agent(member).map_or(0, |state| state.calls_answered)),
        };
        pick.map(|member| vec![member.extension.clone()])
            .unwrap_or_default()
    }

    fn is_free(&self, member: &QueueMember, now: Timestamp, directory: &dyn Directory) -> bool {
        let logged_in =
            !member.dynamic || directory.queue_member_logged_in(&self.id, &member.extension);
        let available = agent_state(directory, &member.extension) == ExtensionState::Available;
        let resting = self.agents.get(&member.extension).is_some_and(|state| {
            state.talking_to.is_some()
                || state.offered_to.is_some()
                || state.wrap_up_until.is_some_and(|until| until > now)
                || state.retry_until.is_some_and(|until| until > now)
        });
        logged_in && available && !resting
    }

    /// Whether anyone is staffing the queue: logged in and registered, even if busy right now.
    fn staffed(&self, directory: &dyn Directory) -> bool {
        self.settings.members.iter().any(|member| {
            let on_a_queue_call = self
                .agents
                .get(&member.extension)
                .is_some_and(|state| state.talking_to.is_some());
            let logged_in =
                !member.dynamic || directory.queue_member_logged_in(&self.id, &member.extension);
            logged_in && (on_a_queue_call || is_reachable(directory, &member.extension))
        })
    }

    /// When nobody is free but someone is only resting (wrap-up, retry), wake up when they stop.
    fn schedule_recheck(
        &mut self,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<QueueAction>,
    ) {
        if self.recheck.is_some() {
            return;
        }
        let soonest = self
            .settings
            .members
            .iter()
            .filter(|member| {
                let logged_in = !member.dynamic
                    || directory.queue_member_logged_in(&self.id, &member.extension);
                logged_in && agent_state(directory, &member.extension) == ExtensionState::Available
            })
            .filter_map(|member| self.agents.get(&member.extension))
            .filter(|state| state.talking_to.is_none() && state.offered_to.is_none())
            .filter_map(|state| {
                [state.wrap_up_until, state.retry_until]
                    .into_iter()
                    .flatten()
                    .filter(|until| *until > now)
                    .max()
            })
            .min();
        if let Some(until) = soonest {
            let after_ms = until
                .duration_since(now)
                .as_millis()
                .try_into()
                .unwrap_or(0);
            self.recheck = Some(self.start_timer(after_ms, TimerPurpose::Recheck, out));
        }
    }

    fn remove_waiter(&mut self, call: CallKey, out: &mut Vec<QueueAction>) {
        let Some(index) = self.waiting.iter().position(|waiter| waiter.call == call) else {
            return;
        };
        let waiter = self.waiting.remove(index);
        self.cancel_timer(waiter.max_wait, out);
        if let Some(announce) = waiter.announce {
            self.cancel_timer(announce, out);
        }
        if let Some(offer) = waiter.offer {
            self.cancel_timer(offer.timer, out);
            out.push(QueueAction::CancelOffer { call });
            for agent in &offer.agents {
                if let Some(state) = self.agents.get_mut(agent) {
                    state.offered_to = None;
                }
            }
        }
    }

    fn take_offer(&mut self, call: CallKey) -> Option<Offer> {
        let offer = self
            .waiting
            .iter_mut()
            .find(|waiter| waiter.call == call)
            .and_then(|waiter| waiter.offer.take())?;
        for agent in &offer.agents {
            if let Some(state) = self.agents.get_mut(agent) {
                state.offered_to = None;
            }
        }
        Some(offer)
    }

    /// Agents who were offered a call and did not take it are left alone for the retry pause.
    fn rest_agents(&mut self, agents: &[ExtensionId], now: Timestamp) {
        let retry = seconds(self.settings.agent_retry_secs);
        for agent in agents {
            if let Some(state) = self.agents.get_mut(agent) {
                state.retry_until = now.checked_add(retry).ok();
            }
        }
    }

    fn start_timer(
        &mut self,
        after_ms: u64,
        purpose: TimerPurpose,
        out: &mut Vec<QueueAction>,
    ) -> QueueTimerId {
        self.next_timer += 1;
        let timer = QueueTimerId(self.next_timer);
        self.timers.insert(timer, purpose);
        out.push(QueueAction::StartTimer { timer, after_ms });
        timer
    }

    fn cancel_timer(&mut self, timer: QueueTimerId, out: &mut Vec<QueueAction>) {
        if self.timers.remove(&timer).is_some() {
            out.push(QueueAction::CancelTimer { timer });
        }
    }
}

fn seconds(value: u16) -> SignedDuration {
    SignedDuration::from_secs(i64::from(value))
}

/// Whether an agent can be offered a caller, as far as this side can tell.
///
/// **An agent who rings in Microsoft Teams counts as available.** Their extension has no phone of its own
/// registered here — that is what binding it to Teams means — so the registrar reads it as switched off, and
/// a queue that went by that alone would never offer a caller to anybody who works in Teams. Teams' own
/// presence is not something this PBX reads, so the honest answer is "reachable": a Teams user who is busy
/// declines the offer, and the queue rests them as it rests a busy desk phone.
fn agent_state(directory: &dyn Directory, extension: &ExtensionId) -> ExtensionState {
    if directory.rings_teams(extension) {
        ExtensionState::Available
    } else {
        directory.extension_state(extension)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory::StaticDirectory;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("timestamp")
    }

    fn later(start: Timestamp, seconds: i64) -> Timestamp {
        start
            .checked_add(SignedDuration::from_secs(seconds))
            .expect("in range")
    }

    const T0: &str = "2026-09-16T15:28:00Z";
    const CALLER: CallKey = CallKey(1);
    const SECOND_CALLER: CallKey = CallKey(2);

    fn member(extension: &str, priority: u8) -> QueueMember {
        QueueMember {
            extension: ExtensionId::from(extension),
            priority,
            dynamic: false,
        }
    }

    fn settings(strategy: QueueStrategy, members: Vec<QueueMember>) -> QueueSettings {
        QueueSettings {
            name: "Sales".to_owned(),
            strategy,
            max_wait_secs: 180,
            join_when_empty: true,
            leave_when_empty: false,
            hold_music: Some(PromptId::from("hold")),
            announcements: None,
            agent_ring_secs: 20,
            agent_retry_secs: 5,
            wrap_up_secs: 15,
            members,
        }
    }

    fn states(states: &[(&str, ExtensionState)]) -> StaticDirectory {
        states
            .iter()
            .fold(StaticDirectory::new(), |directory, (extension, state)| {
                directory.with_extension_state(*extension, *state)
            })
    }

    #[test]
    fn settings_name_their_members_and_prompts() {
        let mut sales = settings(
            QueueStrategy::Linear,
            vec![member("201", 1), member("202", 2)],
        );
        sales.announcements = Some(QueueAnnouncements {
            every_secs: 30,
            position: true,
            prompt: Some(PromptId::from("thanks")),
        });
        let (alex, sam) = (ExtensionId::from("201"), ExtensionId::from("202"));
        let (hold, thanks) = (PromptId::from("hold"), PromptId::from("thanks"));
        assert_eq!(
            sales.references(),
            vec![
                Reference::Extension(&alex),
                Reference::Extension(&sam),
                Reference::Prompt(&hold),
                Reference::Prompt(&thanks),
            ]
        );
    }

    fn engine(settings: QueueSettings) -> QueueEngine {
        QueueEngine::new(QueueId::from("sales"), settings)
    }

    fn offers(actions: &[QueueAction]) -> Vec<Vec<&str>> {
        actions
            .iter()
            .filter_map(|action| match action {
                QueueAction::Offer { agents, .. } => {
                    Some(agents.iter().map(ExtensionId::as_str).collect())
                }
                _ => None,
            })
            .collect()
    }

    fn timer_for(actions: &[QueueAction], after_ms: u64) -> QueueTimerId {
        actions
            .iter()
            .find_map(|action| match action {
                QueueAction::StartTimer {
                    timer,
                    after_ms: ms,
                } if *ms == after_ms => Some(*timer),
                _ => None,
            })
            .expect("a timer of that length")
    }

    #[test]
    fn a_caller_joining_hears_hold_music_and_is_offered_to_everyone_free() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
            ("203", ExtensionState::Busy),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 1), member("203", 1)],
        ));
        let actions = queue.join(CALLER, at(T0), &directory);
        assert!(actions.contains(&QueueAction::StartHoldMusic {
            call: CALLER,
            prompt: PromptId::from("hold")
        }));
        assert_eq!(offers(&actions), vec![vec!["201", "202"]]);
    }

    #[test]
    fn an_agent_who_rings_in_teams_is_offered_though_no_phone_of_theirs_is_registered() {
        // 201 rings a Teams user and has no phone registered, which is what a Teams-bound extension looks
        // like to the registrar; 202 is an ordinary phone that is switched off.
        let directory = states(&[
            ("201", ExtensionState::Unavailable),
            ("202", ExtensionState::Unavailable),
        ])
        .with_teams_line("201");
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 1)],
        ));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["201"]]
        );
        // The control: unbound, the same 201 is a phone that is switched off, and nobody is offered.
        let unbound = states(&[
            ("201", ExtensionState::Unavailable),
            ("202", ExtensionState::Unavailable),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 1)],
        ));
        assert!(offers(&queue.join(CALLER, at(T0), &unbound)).is_empty());
    }

    #[test]
    fn linear_offers_the_first_free_member_in_order() {
        let directory = states(&[
            ("201", ExtensionState::Busy),
            ("202", ExtensionState::Available),
            ("203", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![member("201", 1), member("202", 1), member("203", 1)],
        ));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["202"]]
        );
    }

    #[test]
    fn a_lower_priority_tier_is_only_used_when_nobody_better_is_free() {
        let directory = states(&[
            ("201", ExtensionState::Busy),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 2)],
        ));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["202"]]
        );

        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 2)],
        ));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["201"]]
        );
    }

    #[test]
    fn answering_connects_the_agent_and_stops_the_callers_timers() {
        let directory = states(&[("201", ExtensionState::Available)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        queue.join(CALLER, at(T0), &directory);
        let actions = queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 3),
            &directory,
        );
        assert!(actions.contains(&QueueAction::Connect {
            call: CALLER,
            agent: ExtensionId::from("201")
        }));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, QueueAction::CancelOffer { .. })),
            "the agent who answered keeps the call"
        );
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, QueueAction::CancelTimer { .. }))
        );
        assert!(queue.waiting().is_empty());
    }

    #[test]
    fn an_unanswered_offer_moves_on_and_rests_the_agent() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![member("201", 1), member("202", 1)],
        ));
        let joined = queue.join(CALLER, at(T0), &directory);
        let offer_timer = timer_for(&joined, 20_000);
        let actions = queue.timer_fired(offer_timer, later(at(T0), 20), &directory);
        assert!(actions.contains(&QueueAction::CancelOffer { call: CALLER }));
        assert_eq!(
            offers(&actions),
            vec![vec!["202"]],
            "201 rests for the retry pause"
        );
    }

    #[test]
    fn a_rested_agent_is_offered_again_after_the_retry_pause() {
        let directory = states(&[("201", ExtensionState::Available)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        let joined = queue.join(CALLER, at(T0), &directory);
        let offer_timer = timer_for(&joined, 20_000);
        let actions = queue.timer_fired(offer_timer, later(at(T0), 20), &directory);
        assert!(offers(&actions).is_empty(), "the only agent is resting");
        let recheck = timer_for(&actions, 5_000);
        let actions = queue.timer_fired(recheck, later(at(T0), 25), &directory);
        assert_eq!(offers(&actions), vec![vec!["201"]]);
    }

    #[test]
    fn least_recent_prefers_the_agent_idle_longest() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::LeastRecent,
            vec![member("201", 1), member("202", 1)],
        ));
        // 201 takes a call that ends at T0+60; 202 has never had one, so 202 is idle longest.
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 2),
            &directory,
        );
        queue.agent_call_ended(&ExtensionId::from("201"), later(at(T0), 60), &directory);
        let actions = queue.join(SECOND_CALLER, later(at(T0), 120), &directory);
        assert_eq!(offers(&actions), vec![vec!["202"]]);
    }

    #[test]
    fn fewest_calls_prefers_the_agent_with_fewer_answered() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::FewestCalls,
            vec![member("201", 1), member("202", 1)],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 2),
            &directory,
        );
        queue.agent_call_ended(&ExtensionId::from("201"), later(at(T0), 10), &directory);
        let actions = queue.join(SECOND_CALLER, later(at(T0), 60), &directory);
        assert_eq!(offers(&actions), vec![vec!["202"]]);
    }

    #[test]
    fn wrap_up_keeps_an_agent_free_of_calls_for_a_while() {
        let directory = states(&[("201", ExtensionState::Available)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 2),
            &directory,
        );
        queue.agent_call_ended(&ExtensionId::from("201"), later(at(T0), 30), &directory);
        let actions = queue.join(SECOND_CALLER, later(at(T0), 35), &directory);
        assert!(
            offers(&actions).is_empty(),
            "201 is wrapping up until T0+45"
        );
        let recheck = timer_for(&actions, 10_000);
        let actions = queue.timer_fired(recheck, later(at(T0), 45), &directory);
        assert_eq!(offers(&actions), vec![vec!["201"]]);
    }

    #[test]
    fn only_the_front_of_the_line_is_offered() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![member("201", 1), member("202", 1)],
        ));
        let first = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&first), vec![vec!["201"]]);
        let second = queue.join(SECOND_CALLER, later(at(T0), 1), &directory);
        assert!(
            offers(&second).is_empty(),
            "the second caller waits behind the first"
        );
        let answered = queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 3),
            &directory,
        );
        assert_eq!(
            offers(&answered),
            vec![vec!["202"]],
            "now the second caller is at the front"
        );
    }

    #[test]
    fn waiting_the_maximum_takes_the_failover_route() {
        let directory = states(&[("201", ExtensionState::Busy)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        let joined = queue.join(CALLER, at(T0), &directory);
        let max_wait = timer_for(&joined, 180_000);
        let actions = queue.timer_fired(max_wait, later(at(T0), 180), &directory);
        assert!(actions.contains(&QueueAction::Failover {
            call: CALLER,
            reason: FailoverReason::MaxWait
        }));
        assert!(queue.waiting().is_empty());
    }

    #[test]
    fn an_empty_queue_turns_callers_away_when_configured_to() {
        let directory = states(&[("201", ExtensionState::Unavailable)]);
        let mut closed = settings(QueueStrategy::Linear, vec![member("201", 1)]);
        closed.join_when_empty = false;
        let mut queue = engine(closed);
        assert_eq!(
            queue.join(CALLER, at(T0), &directory),
            vec![QueueAction::Failover {
                call: CALLER,
                reason: FailoverReason::Empty
            }]
        );
    }

    #[test]
    fn busy_agents_still_staff_the_queue() {
        let directory = states(&[("201", ExtensionState::Busy)]);
        let mut settings = settings(QueueStrategy::Linear, vec![member("201", 1)]);
        settings.join_when_empty = false;
        let mut queue = engine(settings);
        let actions = queue.join(CALLER, at(T0), &directory);
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, QueueAction::Failover { .. })),
            "a busy agent will be free soon; the caller waits"
        );
    }

    #[test]
    fn dynamic_members_only_count_while_logged_in() {
        let mut settings = settings(
            QueueStrategy::RingAll,
            vec![
                QueueMember {
                    extension: ExtensionId::from("201"),
                    priority: 1,
                    dynamic: true,
                },
                member("202", 1),
            ],
        );
        settings.join_when_empty = true;
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings.clone());
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["202"]]
        );

        let directory = directory.with_queue_login("sales", "201");
        let mut queue = engine(settings);
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["201", "202"]]
        );
    }

    #[test]
    fn leave_when_empty_sends_waiting_callers_to_failover_when_the_last_agent_goes() {
        let mut settings = settings(QueueStrategy::Linear, vec![member("201", 1)]);
        settings.leave_when_empty = true;
        let mut queue = engine(settings);
        queue.join(CALLER, at(T0), &states(&[("201", ExtensionState::Busy)]));
        let actions = queue.agents_changed(
            later(at(T0), 30),
            &states(&[("201", ExtensionState::Unavailable)]),
        );
        assert!(actions.contains(&QueueAction::Failover {
            call: CALLER,
            reason: FailoverReason::Empty
        }));
    }

    #[test]
    fn announcements_tell_the_caller_their_place_and_repeat() {
        let directory = states(&[("201", ExtensionState::Busy)]);
        let mut settings = settings(QueueStrategy::Linear, vec![member("201", 1)]);
        settings.announcements = Some(QueueAnnouncements {
            every_secs: 30,
            position: true,
            prompt: Some(PromptId::from("thanks-for-waiting")),
        });
        let mut queue = engine(settings);
        queue.join(CALLER, at(T0), &directory);
        let joined = queue.join(SECOND_CALLER, later(at(T0), 1), &directory);
        let announce = timer_for(&joined, 30_000);
        let actions = queue.timer_fired(announce, later(at(T0), 31), &directory);
        assert!(actions.contains(&QueueAction::Announce {
            call: SECOND_CALLER,
            position: Some(2),
            prompt: Some(PromptId::from("thanks-for-waiting"))
        }));
        assert!(
            actions.iter().any(|action| matches!(
                action,
                QueueAction::StartTimer {
                    after_ms: 30_000,
                    ..
                }
            )),
            "the next announcement is scheduled"
        );
    }

    #[test]
    fn a_caller_leaving_frees_the_agents_offered_to_them() {
        let directory = states(&[("201", ExtensionState::Available)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        queue.join(CALLER, at(T0), &directory);
        queue.join(SECOND_CALLER, later(at(T0), 1), &directory);
        let actions = queue.leave(CALLER, later(at(T0), 5), &directory);
        assert!(actions.contains(&QueueAction::CancelOffer { call: CALLER }));
        assert_eq!(
            offers(&actions),
            vec![vec!["201"]],
            "201 is offered the next caller at once"
        );
        assert_eq!(queue.waiting(), vec![SECOND_CALLER]);
    }

    #[test]
    fn a_stale_answer_after_the_offer_moved_on_is_ignored() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![member("201", 1), member("202", 1)],
        ));
        let joined = queue.join(CALLER, at(T0), &directory);
        queue.timer_fired(timer_for(&joined, 20_000), later(at(T0), 20), &directory);
        let actions = queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 21),
            &directory,
        );
        assert!(
            actions.is_empty(),
            "201's offer was withdrawn; 202 is being offered now"
        );
    }

    #[test]
    fn settings_round_trip_through_json() {
        let settings = settings(QueueStrategy::LeastRecent, vec![member("201", 1)]);
        let json = serde_json::to_string(&settings).expect("serialize");
        assert!(json.contains("\"least_recent\""));
        let back: QueueSettings = serde_json::from_str(&json).expect("parse");
        assert_eq!(back, settings);
    }
}
