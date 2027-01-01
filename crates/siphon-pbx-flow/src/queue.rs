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

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::directory::{Directory, ExtensionState};
use crate::distribution::{Candidate, Rule, choose};
use crate::ids::{ExtensionId, PromptId, QueueId, VoiceBotId};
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
    /// The free agent furthest below its share (its weight over the members' total) of the queue's calls
    /// answered today, in the organisation's day. Deterministic: no random number, and a tie goes to the
    /// member listed first. The choice is [`crate::distribution::choose`], the rule a voice bot pool splits
    /// its calls by. An agent who is away or logged out is left out of the split. The split is per day and
    /// approximate across nodes (a node sees another's answers up to a second late); on one node never two
    /// offers at once.
    Weighted,
}

/// Who takes a queue's calls: a person at an extension, or a voice bot.
///
/// The one identity the engine, the strategy and the live adapter all use for an agent, so a bot sits in the
/// same list, the same strategy and the same priority tiers as a phone. It orders extensions before bots, which
/// matters only for a stable map key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueAgent {
    Extension(ExtensionId),
    Bot(VoiceBotId),
}

impl QueueAgent {
    /// The agent's id as text: the extension's number or the bot's id. For a log line; never parse it back.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Extension(extension) => extension.as_str(),
            Self::Bot(bot) => bot.as_str(),
        }
    }

    /// The extension, if this agent is one.
    pub fn extension(&self) -> Option<&ExtensionId> {
        match self {
            Self::Extension(extension) => Some(extension),
            Self::Bot(_) => None,
        }
    }

    /// The voice bot, if this agent is one.
    pub fn bot(&self) -> Option<&VoiceBotId> {
        match self {
            Self::Extension(_) => None,
            Self::Bot(bot) => Some(bot),
        }
    }

    /// The name the agent's answered calls are counted under, in the day counters a queue that offers by
    /// percentage reads ([`Directory::queue_answered_today`]). The same for a phone and a bot, and stable: a
    /// stored count is found again by it.
    pub fn count_name(&self) -> String {
        match self {
            Self::Extension(extension) => format!("ext:{}", extension.as_str()),
            Self::Bot(bot) => format!("bot:{}", bot.as_str()),
        }
    }

    /// The agent a [count name](Self::count_name) names, or `None` for a name this never wrote.
    pub fn from_count_name(name: &str) -> Option<Self> {
        if let Some(extension) = name.strip_prefix("ext:") {
            Some(Self::Extension(ExtensionId::from(extension)))
        } else {
            name.strip_prefix("bot:")
                .map(|bot| Self::Bot(VoiceBotId::from(bot)))
        }
    }
}

/// How much one answer adds to a day's count under [`QueueStrategy::Weighted`]: a call is a thousand, so a member
/// who was away can be credited a fraction of one ([`QueueEngine::answer_credits`]).
pub const ANSWER_UNIT: u64 = 1000;

/// What a queue's answered calls are counted under in the day counters it shares with a voice bot pool: a
/// scope of its own, so a queue and a pool never count into each other.
pub fn count_scope(queue: &QueueId) -> String {
    format!("queue:{}", queue.as_str())
}

impl From<ExtensionId> for QueueAgent {
    fn from(extension: ExtensionId) -> Self {
        Self::Extension(extension)
    }
}

impl From<VoiceBotId> for QueueAgent {
    fn from(bot: VoiceBotId) -> Self {
        Self::Bot(bot)
    }
}

/// An agent in a queue.
///
/// Written as `{"extension": "201", "priority": 1}` for a phone and `{"bot": "<id>", "priority": 1,
/// "max_concurrent": 3}` for a voice bot: exactly one of `extension` and `bot`, which [`QueueMemberWire`]
/// checks, so the stored shape of every phone member is the one it always had.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "QueueMemberWire", into = "QueueMemberWire")]
pub struct QueueMember {
    pub agent: QueueAgent,
    /// 1 is offered first; higher numbers only when nobody at a lower number is free.
    pub priority: u8,
    /// A dynamic member takes calls only while logged in to the queue; a static one always does. A voice bot
    /// has no phone to log in from, so it is never dynamic.
    pub dynamic: bool,
    /// How many of this queue's calls a voice bot holds at once; `None` is no maximum. Meaningless for a
    /// phone, which takes one call at a time, and refused there.
    pub max_concurrent: Option<u32>,
    /// The member's relative weight under [`QueueStrategy::Weighted`]; the console shows it as its share of
    /// the members' total, so the weights need not add up to 100. Read by no other strategy.
    pub weight: u32,
}

impl QueueMember {
    /// A phone that is always a member.
    pub fn extension(extension: impl Into<ExtensionId>, priority: u8) -> Self {
        Self {
            agent: QueueAgent::Extension(extension.into()),
            priority,
            dynamic: false,
            max_concurrent: None,
            weight: crate::model::default_pool_weight(),
        }
    }

    /// The same member with a weight.
    pub fn with_weight(mut self, weight: u32) -> Self {
        self.weight = weight;
        self
    }

    /// A voice bot that takes at most `max_concurrent` calls at once.
    pub fn bot(bot: impl Into<VoiceBotId>, priority: u8, max_concurrent: Option<u32>) -> Self {
        Self {
            agent: QueueAgent::Bot(bot.into()),
            priority,
            dynamic: false,
            max_concurrent,
            weight: crate::model::default_pool_weight(),
        }
    }
}

/// A member as written: the two kinds of agent are two optional fields, so a phone member keeps the shape it
/// has always had. Only [`QueueMember`] is used anywhere else.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueMemberWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extension: Option<ExtensionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bot: Option<VoiceBotId>,
    priority: u8,
    #[serde(default)]
    dynamic: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_concurrent: Option<u32>,
    /// Absent is 1, and 1 is not written, so the stored shape of a member that has no weight is unchanged.
    #[serde(
        default = "crate::model::default_pool_weight",
        skip_serializing_if = "is_default_weight"
    )]
    weight: u32,
}

fn is_default_weight(weight: &u32) -> bool {
    *weight == crate::model::default_pool_weight()
}

impl TryFrom<QueueMemberWire> for QueueMember {
    type Error = String;

    fn try_from(wire: QueueMemberWire) -> Result<Self, String> {
        let agent = match (wire.extension, wire.bot) {
            (Some(extension), None) => QueueAgent::Extension(extension),
            (None, Some(bot)) => QueueAgent::Bot(bot),
            (Some(_), Some(_)) => {
                return Err("a queue member is an extension or a voice bot, not both".to_owned());
            }
            (None, None) => {
                return Err("a queue member names an extension or a voice bot".to_owned());
            }
        };
        match &agent {
            QueueAgent::Extension(_) if wire.max_concurrent.is_some() => {
                return Err("max_concurrent applies to a voice bot, not an extension".to_owned());
            }
            QueueAgent::Bot(_) if wire.dynamic => {
                return Err(
                    "a voice bot cannot be a dynamic member: it has no phone to log in from"
                        .to_owned(),
                );
            }
            _ => {}
        }
        Ok(Self {
            agent,
            priority: wire.priority,
            dynamic: wire.dynamic,
            max_concurrent: wire.max_concurrent,
            weight: wire.weight,
        })
    }
}

impl From<QueueMember> for QueueMemberWire {
    fn from(member: QueueMember) -> Self {
        let (extension, bot) = match member.agent {
            QueueAgent::Extension(extension) => (Some(extension), None),
            QueueAgent::Bot(bot) => (None, Some(bot)),
        };
        Self {
            extension,
            bot,
            priority: member.priority,
            dynamic: member.dynamic,
            max_concurrent: member.max_concurrent,
            weight: member.weight,
        }
    }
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
            .map(|member| match &member.agent {
                QueueAgent::Extension(extension) => Reference::Extension(extension),
                QueueAgent::Bot(bot) => Reference::VoiceBot(bot),
            })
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
/// member logged in, if their membership is dynamic, not on a break, and registered).
///
/// The answer a queue gives at the door, asked without a call in it, so a caller can be refused before they are
/// taken off whatever has them. It cannot see an agent who is only busy on another queue call (that is the
/// running queue's own state), so it can refuse a queue the live one would admit; never the other way round
/// except for a race the live queue answers with its failover.
pub fn admits(id: &QueueId, settings: &QueueSettings, directory: &dyn Directory) -> bool {
    settings.join_when_empty
        || settings.members.iter().any(|member| match &member.agent {
            QueueAgent::Extension(extension) => {
                (!member.dynamic || directory.queue_member_logged_in(id, extension))
                    && !directory.queue_member_paused(id, extension)
                    && is_reachable(directory, extension)
            }
            QueueAgent::Bot(bot) => directory.has_voice_bot(bot),
        })
}

/// Whether `member` could be offered a caller now, as far as the directory can tell: a phone that is logged in
/// (if dynamic), is not on a break from this queue, can take a call and is not on do-not-disturb, or a voice bot
/// the organisation has that holds fewer calls than its maximum.
///
/// For a reader outside the running queue, as [`admits`] is. An agent wrapping up, resting after an unanswered
/// offer or on a call their phone's state does not show is the running queue's to know, so a reader that has the
/// cluster's word on who is busy takes those out as well.
pub fn member_available(id: &QueueId, member: &QueueMember, directory: &dyn Directory) -> bool {
    match &member.agent {
        QueueAgent::Extension(extension) => {
            (!member.dynamic || directory.queue_member_logged_in(id, extension))
                && !directory.queue_member_paused(id, extension)
                && agent_state(directory, extension) == ExtensionState::Available
        }
        QueueAgent::Bot(bot) => {
            directory.has_voice_bot(bot)
                && member
                    .max_concurrent
                    .is_none_or(|most| directory.bot_active_calls(bot) < most)
        }
    }
}

/// What the cluster knows an agent is doing that the directory does not show: on a call, being offered a queue
/// caller, or wrapping up after a queue call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engaged {
    OnCall,
    Ringing,
    WrappingUp,
}

/// Where one member of a queue stands now, for a reader that counts them (the queue status). Every member is in
/// exactly one state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberState {
    /// Could be offered a caller now: what [`member_available`] says, and not engaged anywhere in the cluster.
    Available,
    /// Being offered a queue caller.
    Ringing,
    /// On a call; a voice bot holding as many calls as it may.
    OnCall,
    /// Wrapping up after a queue call.
    WrapUp,
    /// On a break from this queue, on do-not-disturb, or with nothing that can be reached (no phone registered,
    /// no app, no Teams); a voice bot the organisation does not have.
    Away,
    /// A member who logs in to the queue and is not logged in to it.
    LoggedOut,
}

impl MemberState {
    /// Whether the member is there: logged in and not away, whatever they are doing. Somebody who is on a call,
    /// being offered one or wrapping up is present; somebody on a break, on do-not-disturb, unreachable or not
    /// logged in is not.
    pub fn is_present(self) -> bool {
        !matches!(self, Self::Away | Self::LoggedOut)
    }
}

/// The state of `member` in queue `id`, from the directory and what the cluster says it is `engaged` in.
///
/// The first that applies wins: logged out, on a call, ringing, wrapping up, away, available. So an agent who is
/// not logged in is counted as that whatever else they do, and one on a call is on a call whether or not their
/// break has started. [`MemberState::Available`] is exactly [`member_available`] with nothing engaged.
pub fn member_state(
    id: &QueueId,
    member: &QueueMember,
    directory: &dyn Directory,
    engaged: Option<Engaged>,
) -> MemberState {
    match &member.agent {
        QueueAgent::Extension(extension) => {
            if member.dynamic && !directory.queue_member_logged_in(id, extension) {
                return MemberState::LoggedOut;
            }
            let state = agent_state(directory, extension);
            match engaged {
                Some(Engaged::OnCall) => return MemberState::OnCall,
                _ if state == ExtensionState::Busy => return MemberState::OnCall,
                Some(Engaged::Ringing) => return MemberState::Ringing,
                Some(Engaged::WrappingUp) => return MemberState::WrapUp,
                None => {}
            }
            if directory.queue_member_paused(id, extension) || state != ExtensionState::Available {
                MemberState::Away
            } else {
                MemberState::Available
            }
        }
        QueueAgent::Bot(bot) => {
            if !directory.has_voice_bot(bot) {
                MemberState::Away
            } else if member_available(id, member, directory) {
                MemberState::Available
            } else {
                MemberState::OnCall
            }
        }
    }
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailoverReason {
    /// Waited the queue's maximum.
    MaxWait,
    /// Nobody staffs the queue.
    Empty,
    /// The caller is already with one of this queue's voice bot agents, which asked to put them back in the
    /// same queue: joining would only send them round again.
    Looped,
}

impl std::fmt::Display for FailoverReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::MaxWait => "waited the maximum time",
            Self::Empty => "nobody is staffing the queue",
            Self::Looped => "the caller is already with one of this queue's bot agents",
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
        agents: Vec<QueueAgent>,
    },
    /// Stop ringing agents for this caller.
    CancelOffer {
        call: CallKey,
    },
    /// Connect the caller to the agent who answered.
    Connect {
        call: CallKey,
        agent: QueueAgent,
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
    /// When the caller joined the line, which is what orders it. For a caller taken over from another
    /// owner it is the original join time, not the moment this engine heard of them.
    joined_at: Timestamp,
    max_wait: QueueTimerId,
    announce: Option<QueueTimerId>,
    offer: Option<Offer>,
    /// Voice bots whose offer for this caller failed, so the same caller is not offered to them again. A bot
    /// has no retry pause to rest in, and one that cannot take a call would otherwise be offered it in a
    /// loop; a *later* caller is offered to it as usual.
    tried_bots: BTreeSet<VoiceBotId>,
}

#[derive(Debug)]
struct Offer {
    agents: Vec<QueueAgent>,
    timer: QueueTimerId,
}

#[derive(Debug, Default)]
struct Agent {
    last_call_ended: Option<Timestamp>,
    calls_answered: u32,
    /// The queue calls the agent holds now: at most one for a phone, up to its maximum for a bot.
    talking: BTreeSet<CallKey>,
    offered_to: Option<CallKey>,
    wrap_up_until: Option<Timestamp>,
    retry_until: Option<Timestamp>,
}

/// Why a member is not offered the caller at the front of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unoffered {
    /// A dynamic member who is not logged in to the queue.
    NotLoggedIn,
    /// On a break from the queue.
    OnBreak,
    /// No phone of theirs is registered, or they are on do-not-disturb with only an app to ring.
    Unavailable,
    /// Registered and on a call, as far as the directory says.
    Busy,
    /// Talking to a caller of this queue.
    OnQueueCall,
    /// Being rung for a caller of this queue.
    Offered,
    /// In wrap-up after a queue call, until this instant.
    WrapUp { until: Timestamp },
    /// Resting after an offer nobody took, until this instant.
    Retry { until: Timestamp },
    /// A voice bot the organisation no longer has.
    BotGone,
    /// A voice bot this caller was already offered to in vain.
    BotTried,
    /// A voice bot holding as many calls as it may.
    BotFull,
}

impl Unoffered {
    /// The reason as one word, for a log line.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotLoggedIn => "not_logged_in",
            Self::OnBreak => "on_break",
            Self::Unavailable => "unavailable",
            Self::Busy => "busy",
            Self::OnQueueCall => "on_queue_call",
            Self::Offered => "offered",
            Self::WrapUp { .. } => "wrap_up",
            Self::Retry { .. } => "retry",
            Self::BotGone => "bot_gone",
            Self::BotTried => "bot_tried",
            Self::BotFull => "bot_full",
        }
    }

    /// When the reason ends by itself, for the two that do.
    pub fn until(&self) -> Option<Timestamp> {
        match self {
            Self::WrapUp { until } | Self::Retry { until } => Some(*until),
            _ => None,
        }
    }
}

/// One queue's line and agents.
#[derive(Debug)]
pub struct QueueEngine {
    id: QueueId,
    settings: QueueSettings,
    waiting: Vec<Waiter>,
    agents: BTreeMap<QueueAgent, Agent>,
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
            .map(|member| (member.agent.clone(), Agent::default()))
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
        self.join_waited(call, now, directory, None)
    }

    /// A caller who was already waiting arrives, `waited_ms` into their wait: the owner of the queue they
    /// were in is gone and this engine takes them over.
    ///
    /// **They keep what they had.** Their place in the line is the one their original join time gives them
    /// (never ahead of the caller at the front while that one is being offered to agents, whose ring is not
    /// to be pulled out from under them), their maximum wait is what remains of it, and **they are not
    /// started on hold music again**: it has been playing where the caller is all along, and starting it
    /// would gap it.
    pub fn join_resumed(
        &mut self,
        call: CallKey,
        now: Timestamp,
        directory: &dyn Directory,
        waited_ms: u64,
    ) -> Vec<QueueAction> {
        self.join_waited(call, now, directory, Some(waited_ms))
    }

    fn join_waited(
        &mut self,
        call: CallKey,
        now: Timestamp,
        directory: &dyn Directory,
        resumed: Option<u64>,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        if self.would_loop(call) {
            // Answered rather than dropped: the caller leaves by the failover route and is not left with
            // nothing driving them. See [`QueueEngine::would_loop`].
            out.push(QueueAction::Failover {
                call,
                reason: FailoverReason::Looped,
            });
            return out;
        }
        if !self.settings.join_when_empty && !self.staffed(directory) {
            out.push(QueueAction::Failover {
                call,
                reason: FailoverReason::Empty,
            });
            return out;
        }
        if resumed.is_none()
            && let Some(prompt) = self.settings.hold_music.clone()
        {
            out.push(QueueAction::StartHoldMusic { call, prompt });
        }
        let waited_ms = resumed.unwrap_or(0);
        let max_wait = self.start_timer(
            (u64::from(self.settings.max_wait_secs) * 1000).saturating_sub(waited_ms),
            TimerPurpose::MaxWait(call),
            &mut out,
        );
        let announce = self
            .settings
            .announcements
            .as_ref()
            .map(|announcements| u64::from(announcements.every_secs) * 1000)
            .map(|every_ms| self.start_timer(every_ms, TimerPurpose::Announce(call), &mut out));
        let joined_at = i64::try_from(waited_ms)
            .ok()
            .and_then(|waited| now.checked_sub(SignedDuration::from_millis(waited)).ok())
            .unwrap_or(now);
        let waiter = Waiter {
            call,
            joined_at,
            max_wait,
            announce,
            offer: None,
            tried_bots: BTreeSet::new(),
        };
        // After everyone who joined at or before this caller did, and never before a front caller who holds
        // an offer. A new caller joins "now", which is never before anyone, so for them this is the end.
        let held_front = usize::from(
            self.waiting
                .first()
                .is_some_and(|front| front.offer.is_some()),
        );
        let place = self
            .waiting
            .partition_point(|other| other.joined_at <= joined_at)
            .max(held_front);
        self.waiting.insert(place, waiter);
        self.dispatch(now, directory, &mut out);
        out
    }

    /// Whether `call` is with one of this queue's voice bot agents now.
    ///
    /// **The self-transfer rule.** A bot agent that transfers its caller into the queue it is an agent of
    /// would hand the caller to the same queue, which offers them to a bot again, which can transfer them
    /// again. [`QueueEngine::join`] answers such a join with [`FailoverReason::Looped`], and the live
    /// adapter asks this first so the bot is told its transfer was refused rather than left to wait for a
    /// failover. A bot agent of *another* queue, or a phone agent of this one, may transfer the caller in.
    pub fn would_loop(&self, call: CallKey) -> bool {
        self.agents.iter().any(|(agent, state)| {
            matches!(agent, QueueAgent::Bot(_)) && state.talking.contains(&call)
        })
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
        agent: impl Into<QueueAgent>,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let agent = agent.into();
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
            state.talking.insert(call);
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
            self.rest_agents(call, &offer.agents, now);
        }
        self.dispatch(now, directory, &mut out);
        out
    }

    /// An agent's queue call `call` ended. A phone's wrap-up starts; a voice bot has none, and is free again
    /// as soon as it holds fewer calls than its maximum.
    pub fn agent_call_ended(
        &mut self,
        agent: &QueueAgent,
        call: CallKey,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Vec<QueueAction> {
        let mut out = Vec::new();
        let wrap_up = seconds(self.settings.wrap_up_secs);
        if let Some(state) = self.agents.get_mut(agent) {
            state.talking.remove(&call);
            state.last_call_ended = Some(now);
            if matches!(agent, QueueAgent::Extension(_)) {
                state.wrap_up_until = now.checked_add(wrap_up).ok();
            }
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
                    self.rest_agents(call, &offer.agents, now);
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
    ///
    /// Phones and voice bots share the one list: the tiers and the strategy do not care which a member is.
    fn choose(&self, now: Timestamp, directory: &dyn Directory) -> Vec<QueueAgent> {
        let front = self.waiting.first();
        let free: Vec<&QueueMember> = self
            .settings
            .members
            .iter()
            .filter(|member| self.is_free(member, front, now, directory))
            .collect();
        let Some(best) = free.iter().map(|member| member.priority).min() else {
            return Vec::new();
        };
        let tier: Vec<&QueueMember> = free
            .into_iter()
            .filter(|member| member.priority == best)
            .collect();
        let agent = |member: &QueueMember| self.agents.get(&member.agent);
        let pick = match self.settings.strategy {
            QueueStrategy::RingAll => {
                return tier.iter().map(|member| member.agent.clone()).collect();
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
            QueueStrategy::Weighted => self.weighted_pick(&tier, directory),
        };
        pick.map(|member| vec![member.agent.clone()])
            .unwrap_or_default()
    }

    /// The free member of the best tier that is furthest below its share of the queue's calls answered today.
    ///
    /// The one rule a voice bot pool splits by, [`choose`] under [`Rule::Percentage`], so a split that holds in
    /// a pool holds here. **The candidates are the members who are present** ([`QueueEngine::is_present`]) and
    /// only the free ones of the best tier are eligible: a member who is busy, ringing, wrapping up or at its
    /// maximum is skipped without the caller being held for them, and stays a candidate. **A member who is
    /// away (not logged in, or unregistered, or on do-not-disturb) is left out entirely**, so their weight is
    /// not in the total. Leaving them out is only half of it: the counts they would be measured against must
    /// not have grown without them either, which [`QueueEngine::answer_credits`] sees to when each answer is
    /// counted. The day's counts are the directory's ([`Directory::queue_answered_today`]); this never reads
    /// or writes a counter.
    fn weighted_pick<'a>(
        &'a self,
        tier: &[&QueueMember],
        directory: &dyn Directory,
    ) -> Option<&'a QueueMember> {
        let present: Vec<&QueueMember> = self
            .settings
            .members
            .iter()
            .filter(|member| self.is_present(member, directory))
            .collect();
        let candidates: Vec<Candidate> = present
            .iter()
            .map(|member| Candidate {
                weight: member.weight,
                taken: directory.queue_answered_today(&self.id, &member.agent),
                active: 0,
                eligible: tier.iter().any(|free| free.agent == member.agent),
            })
            .collect();
        choose(Rule::Percentage, &candidates).and_then(|index| present.get(index).copied())
    }

    /// What counting one answer by `answering` adds to each member's day, for a queue that offers by
    /// percentage (nothing for any other strategy).
    ///
    /// **A day's count is in answer units, [`ANSWER_UNIT`] to an answer**, so that a member who is away can be
    /// credited a fraction of one. The answering member gets one whole unit; **every member who is away
    /// (not logged in, unregistered, on do-not-disturb, or a bot the organisation no longer has) is credited what its share of that answer comes to**
    /// (`ANSWER_UNIT * its weight / the answering member's weight`), as though it had been present and taken
    /// its share. Without that the counts of the members who answered grow while a member is gone, and on its
    /// return it is that many calls behind and takes every call until it has caught up: the burst the daily
    /// restart exists to prevent. A member who is only busy is not credited, since it is still owed the calls
    /// it was skipped for. The choice is scale-free, so the units change nothing else.
    pub fn answer_credits(
        &self,
        answering: &QueueAgent,
        directory: &dyn Directory,
    ) -> Vec<(QueueAgent, u64)> {
        if self.settings.strategy != QueueStrategy::Weighted {
            return Vec::new();
        }
        let weight_of = |agent: &QueueAgent| {
            self.settings
                .members
                .iter()
                .find(|member| &member.agent == agent)
                .map_or(1, |member| u64::from(member.weight.max(1)))
        };
        let answering_weight = weight_of(answering);
        let mut credits = vec![(answering.clone(), ANSWER_UNIT)];
        for member in &self.settings.members {
            if &member.agent != answering && !self.is_present(member, directory) {
                credits.push((
                    member.agent.clone(),
                    ANSWER_UNIT * u64::from(member.weight.max(1)) / answering_weight,
                ));
            }
        }
        credits
    }

    /// Whether `member` is taking this queue's calls at all, as opposed to being busy with one: a phone that is
    /// logged in (if dynamic), not on a break, registered and not on do-not-disturb, or a voice bot the
    /// organisation has.
    fn is_present(&self, member: &QueueMember, directory: &dyn Directory) -> bool {
        match &member.agent {
            QueueAgent::Extension(extension) => {
                (!member.dynamic || directory.queue_member_logged_in(&self.id, extension))
                    && !directory.queue_member_paused(&self.id, extension)
                    && is_reachable(directory, extension)
            }
            QueueAgent::Bot(bot) => directory.has_voice_bot(bot),
        }
    }

    /// Whether `member` can be offered `waiter` now.
    ///
    /// A phone is free when it is registered and idle, logged in if dynamic, not on a break, and not on a
    /// queue call, being offered one, in wrap-up or resting after an unanswered offer. A voice bot is free when the
    /// organisation still has it, it holds fewer calls than its maximum (see [`QueueEngine::bot_load`]) and
    /// this caller has not already been offered to it in vain. **Wrap-up and the retry pause do not apply to
    /// a bot**: it has no desk to recover at, and it can take its next call the moment one ends.
    fn is_free(
        &self,
        member: &QueueMember,
        waiter: Option<&Waiter>,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> bool {
        self.unoffered(member, waiter, now, directory).is_none()
    }

    /// Why `member` cannot be offered `waiter` now, or `None` when they can: the one rule [`is_free`] goes
    /// by, so what the queue does and what it says of it cannot differ.
    fn unoffered(
        &self,
        member: &QueueMember,
        waiter: Option<&Waiter>,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Option<Unoffered> {
        match &member.agent {
            QueueAgent::Extension(extension) => {
                if member.dynamic && !directory.queue_member_logged_in(&self.id, extension) {
                    return Some(Unoffered::NotLoggedIn);
                }
                if directory.queue_member_paused(&self.id, extension) {
                    return Some(Unoffered::OnBreak);
                }
                match agent_state(directory, extension) {
                    ExtensionState::Available => {}
                    ExtensionState::Busy => return Some(Unoffered::Busy),
                    ExtensionState::Unavailable => return Some(Unoffered::Unavailable),
                }
                let state = self.agents.get(&member.agent)?;
                if !state.talking.is_empty() {
                    return Some(Unoffered::OnQueueCall);
                }
                if state.offered_to.is_some() {
                    return Some(Unoffered::Offered);
                }
                if let Some(until) = state.wrap_up_until.filter(|until| *until > now) {
                    return Some(Unoffered::WrapUp { until });
                }
                state
                    .retry_until
                    .filter(|until| *until > now)
                    .map(|until| Unoffered::Retry { until })
            }
            QueueAgent::Bot(bot) => {
                if !directory.has_voice_bot(bot) {
                    return Some(Unoffered::BotGone);
                }
                if waiter.is_some_and(|waiter| waiter.tried_bots.contains(bot)) {
                    return Some(Unoffered::BotTried);
                }
                member
                    .max_concurrent
                    .is_some_and(|most| self.bot_load(bot, directory) >= most)
                    .then_some(Unoffered::BotFull)
            }
        }
    }

    /// The caller at the front of the line when nobody is being rung for them, with every member who cannot
    /// be offered them and why. `None` when the line is empty or the front caller has an offer out.
    pub fn front_unoffered(
        &self,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> Option<(CallKey, Vec<(QueueAgent, Unoffered)>)> {
        let front = self.waiting.first().filter(|front| front.offer.is_none())?;
        let reasons = self
            .settings
            .members
            .iter()
            .filter_map(|member| {
                self.unoffered(member, Some(front), now, directory)
                    .map(|reason| (member.agent.clone(), reason))
            })
            .collect();
        Some((front.call, reasons))
    }

    /// How many calls a voice bot holds now.
    ///
    /// **The one count a bot's maximum is judged by is the directory's** ([`Directory::bot_active_calls`]):
    /// every call the bot holds, whichever flow or queue gave it, which is what the same bot's pool maximum
    /// counts. A second counter kept here would let one bot be at its maximum in a pool and free in a queue.
    /// This queue's own calls are a floor under it: a directory that lags a call this engine has just
    /// connected, or a snapshot taken before the connection, must not let the bot be offered one call too
    /// many, so the load is the larger of the two. Both are counts of the same calls, never added.
    fn bot_load(&self, bot: &VoiceBotId, directory: &dyn Directory) -> u32 {
        let own = self
            .agents
            .get(&QueueAgent::Bot(bot.clone()))
            .map_or(0, |state| {
                state.talking.len() + usize::from(state.offered_to.is_some())
            });
        directory
            .bot_active_calls(bot)
            .max(u32::try_from(own).unwrap_or(u32::MAX))
    }

    /// Whether anyone is staffing the queue: logged in, not on a break, and registered, even if busy on a call
    /// right now. **A member on a break does not staff it**: a queue whose agents are all on a break behaves as
    /// one nobody has logged in to, so `leave_when_empty` sends its callers on and `join_when_empty` turns new
    /// ones away, rather than keeping callers for agents who are not taking calls. A voice bot staffs it while
    /// the organisation has the bot, however many calls it holds.
    fn staffed(&self, directory: &dyn Directory) -> bool {
        self.settings
            .members
            .iter()
            .any(|member| match &member.agent {
                QueueAgent::Extension(extension) => {
                    let on_a_queue_call = self
                        .agents
                        .get(&member.agent)
                        .is_some_and(|state| !state.talking.is_empty());
                    let logged_in =
                        !member.dynamic || directory.queue_member_logged_in(&self.id, extension);
                    let paused = directory.queue_member_paused(&self.id, extension);
                    logged_in && !paused && (on_a_queue_call || is_reachable(directory, extension))
                }
                QueueAgent::Bot(bot) => directory.has_voice_bot(bot),
            })
    }

    /// When nobody is free but someone is only resting (wrap-up, retry), wake up when they stop. Only phones
    /// rest; a voice bot at its maximum is freed by one of its calls ending, which is its own wake-up.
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
            .filter_map(|member| match &member.agent {
                QueueAgent::Extension(extension) => {
                    let logged_in =
                        !member.dynamic || directory.queue_member_logged_in(&self.id, extension);
                    let paused = directory.queue_member_paused(&self.id, extension);
                    (logged_in
                        && !paused
                        && agent_state(directory, extension) == ExtensionState::Available)
                        .then(|| self.agents.get(&member.agent))
                        .flatten()
                }
                QueueAgent::Bot(_) => None,
            })
            .filter(|state| state.talking.is_empty() && state.offered_to.is_none())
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

    /// Agents who were offered a call and did not take it. A phone is left alone for the retry pause; a
    /// voice bot has no pause, so it is instead not offered *this caller* again.
    fn rest_agents(&mut self, call: CallKey, agents: &[QueueAgent], now: Timestamp) {
        let retry = seconds(self.settings.agent_retry_secs);
        for agent in agents {
            match agent {
                QueueAgent::Extension(_) => {
                    if let Some(state) = self.agents.get_mut(agent) {
                        state.retry_until = now.checked_add(retry).ok();
                    }
                }
                QueueAgent::Bot(bot) => {
                    if let Some(waiter) = self.waiting.iter_mut().find(|waiter| waiter.call == call)
                    {
                        waiter.tried_bots.insert(bot.clone());
                    }
                }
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
/// declines the offer, and the queue rests them as it rests a busy desk phone. What the PBX does know is
/// whether the cluster has them on a call, and then they read busy.
///
/// **An agent with an Arnacon app counts as available although no phone of theirs is registered**: the app
/// is rung beside the phones and woken by a push, so a switched-off desk phone does not make the agent
/// unreachable. Do-not-disturb still keeps them out, and a phone on a call still makes them busy.
///
/// Public so a reader outside the running queue (a voice bot's view of its destinations) reads an extension
/// exactly as the queue does.
pub fn agent_state(directory: &dyn Directory, extension: &ExtensionId) -> ExtensionState {
    if directory.rings_teams(extension) {
        return if directory.extension_state(extension) == ExtensionState::Busy {
            ExtensionState::Busy
        } else {
            ExtensionState::Available
        };
    }
    match directory.extension_state(extension) {
        ExtensionState::Unavailable
            if directory.app_identity(extension).is_some()
                && !directory.extension_do_not_disturb(extension) =>
        {
            ExtensionState::Available
        }
        state => state,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory::StaticDirectory;

    #[test]
    fn a_member_is_available_when_logged_in_reachable_and_free_and_a_bot_when_it_has_room() {
        use crate::directory::ExtensionState;
        let sales = QueueId::from("sales");
        let desk = QueueMember::extension(ExtensionId::from("201"), 1);
        let registered = StaticDirectory::new().with_extension("201", true);
        assert!(member_available(&sales, &desk, &registered));
        assert!(!member_available(&sales, &desk, &StaticDirectory::new()));
        assert!(!member_available(
            &sales,
            &desk,
            &StaticDirectory::new().with_extension_state("201", ExtensionState::Busy)
        ));
        assert!(!member_available(
            &sales,
            &desk,
            &registered.clone().with_do_not_disturb("201")
        ));

        // A dynamic member counts in the queue they are logged in to, and in no other.
        let dynamic = QueueMember {
            dynamic: true,
            ..desk
        };
        assert!(!member_available(&sales, &dynamic, &registered));
        let logged_in = registered.with_queue_login("sales", "201");
        assert!(member_available(&sales, &dynamic, &logged_in));
        assert!(!member_available(
            &QueueId::from("support"),
            &dynamic,
            &logged_in
        ));

        let bot = QueueMember {
            agent: QueueAgent::Bot(VoiceBotId::from("assistant")),
            max_concurrent: Some(2),
            ..QueueMember::extension(ExtensionId::from("201"), 1)
        };
        let has_bot = StaticDirectory::new().with_voice_bot("assistant");
        assert!(!member_available(&sales, &bot, &StaticDirectory::new()));
        assert!(member_available(
            &sales,
            &bot,
            &has_bot.clone().with_bot_active_calls("assistant", 1)
        ));
        assert!(!member_available(
            &sales,
            &bot,
            &has_bot.with_bot_active_calls("assistant", 2)
        ));
    }

    #[test]
    fn a_member_state_names_each_reason_an_agent_cannot_be_offered_a_caller() {
        use crate::directory::ExtensionState;
        let sales = QueueId::from("sales");
        let desk = QueueMember::extension(ExtensionId::from("201"), 1);
        let dynamic = QueueMember {
            dynamic: true,
            ..desk.clone()
        };
        let registered = StaticDirectory::new().with_extension("201", true);
        let state = |member: &QueueMember, directory: &StaticDirectory, engaged| {
            member_state(&sales, member, directory, engaged)
        };

        assert_eq!(state(&desk, &registered, None), MemberState::Available);
        assert_eq!(
            state(&desk, &registered, Some(Engaged::OnCall)),
            MemberState::OnCall
        );
        assert_eq!(
            state(
                &desk,
                &StaticDirectory::new().with_extension_state("201", ExtensionState::Busy),
                None
            ),
            MemberState::OnCall,
            "a phone whose own state is busy is on a call without the cluster saying so"
        );
        assert_eq!(
            state(&desk, &registered, Some(Engaged::Ringing)),
            MemberState::Ringing
        );
        assert_eq!(
            state(&desk, &registered, Some(Engaged::WrappingUp)),
            MemberState::WrapUp
        );
        assert_eq!(
            state(
                &desk,
                &registered.clone().with_queue_pause("sales", "201"),
                None
            ),
            MemberState::Away
        );
        assert_eq!(
            state(&desk, &registered.clone().with_do_not_disturb("201"), None),
            MemberState::Away
        );
        assert_eq!(
            state(&desk, &StaticDirectory::new(), None),
            MemberState::Away,
            "nothing registered"
        );
        assert_eq!(state(&dynamic, &registered, None), MemberState::LoggedOut);
        assert_eq!(
            state(&dynamic, &registered, Some(Engaged::OnCall)),
            MemberState::LoggedOut,
            "a member not logged in is counted as that whatever else they are doing"
        );
        assert_eq!(
            state(
                &dynamic,
                &registered.clone().with_queue_login("sales", "201"),
                None
            ),
            MemberState::Available,
            "the control: the same member logged in is available"
        );
        assert_eq!(
            state(
                &desk,
                &registered.clone().with_queue_pause("sales", "201"),
                Some(Engaged::OnCall)
            ),
            MemberState::OnCall,
            "on a call wins over a break"
        );

        let bot = QueueMember {
            agent: QueueAgent::Bot(VoiceBotId::from("assistant")),
            max_concurrent: Some(2),
            ..desk.clone()
        };
        let has_bot = StaticDirectory::new().with_voice_bot("assistant");
        assert_eq!(
            state(&bot, &StaticDirectory::new(), None),
            MemberState::Away
        );
        assert_eq!(
            state(
                &bot,
                &has_bot.clone().with_bot_active_calls("assistant", 1),
                None
            ),
            MemberState::Available
        );
        assert_eq!(
            state(&bot, &has_bot.with_bot_active_calls("assistant", 2), None),
            MemberState::OnCall
        );
    }

    #[test]
    fn a_member_state_is_available_exactly_when_member_available_says_so_and_nothing_engages_them()
    {
        use crate::directory::ExtensionState;
        let sales = QueueId::from("sales");
        let desk = QueueMember::extension(ExtensionId::from("201"), 1);
        let dynamic = QueueMember {
            dynamic: true,
            ..desk.clone()
        };
        let bot = QueueMember {
            agent: QueueAgent::Bot(VoiceBotId::from("assistant")),
            max_concurrent: Some(1),
            ..desk.clone()
        };
        let registered = StaticDirectory::new().with_extension("201", true);
        let directories = [
            StaticDirectory::new(),
            registered.clone(),
            StaticDirectory::new().with_extension_state("201", ExtensionState::Busy),
            registered.clone().with_do_not_disturb("201"),
            registered.clone().with_queue_pause("sales", "201"),
            registered.clone().with_queue_login("sales", "201"),
            StaticDirectory::new().with_voice_bot("assistant"),
            StaticDirectory::new()
                .with_voice_bot("assistant")
                .with_bot_active_calls("assistant", 1),
        ];
        let mut available = 0;
        for directory in &directories {
            for member in [&desk, &dynamic, &bot] {
                let free = member_available(&sales, member, directory);
                available += usize::from(free);
                assert_eq!(
                    member_state(&sales, member, directory, None) == MemberState::Available,
                    free,
                    "{member:?} in {directory:?}"
                );
            }
        }
        // The control: the table above is not all one answer.
        assert!(available > 0 && available < directories.len() * 3);
    }

    #[test]
    fn a_member_on_a_break_is_not_available_in_that_queue_whether_they_log_in_or_not() {
        let sales = QueueId::from("sales");
        let desk = QueueMember::extension(ExtensionId::from("201"), 1);
        let dynamic = QueueMember {
            dynamic: true,
            ..desk.clone()
        };
        let registered = StaticDirectory::new()
            .with_extension("201", true)
            .with_queue_login("sales", "201");
        // The control: free and logged in, both count.
        assert!(member_available(&sales, &desk, &registered));
        assert!(member_available(&sales, &dynamic, &registered));
        let on_a_break = registered.clone().with_queue_pause("sales", "201");
        assert!(!member_available(&sales, &desk, &on_a_break));
        assert!(!member_available(&sales, &dynamic, &on_a_break));
        // A break from another queue leaves this one alone.
        let elsewhere = registered.with_queue_pause("support", "201");
        assert!(member_available(&sales, &desk, &elsewhere));
    }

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
        QueueMember::extension(extension, priority)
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
                    Some(agents.iter().map(QueueAgent::as_str).collect())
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

    fn reasons(
        queue: &QueueEngine,
        now: Timestamp,
        directory: &StaticDirectory,
    ) -> Vec<(String, &'static str)> {
        let (call, reasons) = queue
            .front_unoffered(now, directory)
            .expect("a caller at the front with no offer out");
        assert_eq!(call, CALLER);
        reasons
            .iter()
            .map(|(agent, reason)| (agent.as_str().to_owned(), reason.as_str()))
            .collect()
    }

    #[test]
    fn a_caller_offered_to_nobody_is_told_why_for_every_member() {
        let mut dynamic = member("204", 1);
        dynamic.dynamic = true;
        let mut sales = settings(
            QueueStrategy::RingAll,
            vec![
                member("201", 1),
                member("202", 1),
                member("203", 1),
                dynamic,
                QueueMember::bot("gone", 1, None),
                QueueMember::bot("full", 1, Some(2)),
            ],
        );
        sales.hold_music = None;
        let directory = states(&[
            ("201", ExtensionState::Busy),
            ("203", ExtensionState::Available),
            ("204", ExtensionState::Available),
        ])
        .with_queue_pause("sales", "203")
        .with_voice_bot("full")
        .with_bot_active_calls("full", 2);
        let mut queue = engine(sales);
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), Vec::<Vec<&str>>::new());
        assert_eq!(
            reasons(&queue, at(T0), &directory),
            vec![
                ("201".to_owned(), "busy"),
                ("202".to_owned(), "unavailable"),
                ("203".to_owned(), "on_break"),
                ("204".to_owned(), "not_logged_in"),
                ("gone".to_owned(), "bot_gone"),
                ("full".to_owned(), "bot_full"),
            ]
        );
    }

    #[test]
    fn a_member_resting_after_an_unanswered_offer_is_said_to_rest_until_then_and_a_free_one_is_not_listed()
     {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Unavailable),
        ]);
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 1)],
        ));
        let actions = queue.join(CALLER, at(T0), &directory);
        // The control: 201 is free, so the caller is offered and there is nothing to explain.
        assert_eq!(offers(&actions), vec![vec!["201"]]);
        assert_eq!(queue.front_unoffered(at(T0), &directory), None);

        let _ = queue.offer_failed(CALLER, later(at(T0), 3), &directory);
        let (_, resting) = queue
            .front_unoffered(later(at(T0), 4), &directory)
            .expect("no offer is out while 201 rests");
        assert_eq!(
            resting,
            vec![
                (
                    QueueAgent::from(ExtensionId::from("201")),
                    Unoffered::Retry {
                        until: later(at(T0), 8)
                    }
                ),
                (
                    QueueAgent::from(ExtensionId::from("202")),
                    Unoffered::Unavailable
                ),
            ]
        );
        assert_eq!(resting[0].1.until(), Some(later(at(T0), 8)));
    }

    #[test]
    fn an_empty_line_has_nobody_to_explain() {
        let queue = engine(settings(QueueStrategy::RingAll, vec![member("201", 1)]));
        assert_eq!(queue.front_unoffered(at(T0), &states(&[])), None);
    }

    #[test]
    fn an_agent_with_an_app_is_offered_though_no_phone_of_theirs_is_registered_unless_on_do_not_disturb()
     {
        // 201 has an Arnacon app and no phone registered: the app is woken by a push, so the agent is
        // reachable. 202 is an ordinary phone that is switched off.
        let directory = states(&[
            ("201", ExtensionState::Unavailable),
            ("202", ExtensionState::Unavailable),
        ])
        .with_app_line("201", "alice.example.global");
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 1)],
        ));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &directory)),
            vec![vec!["201"]]
        );
        // On do-not-disturb the agent takes no call, on the app either.
        let resting = states(&[
            ("201", ExtensionState::Unavailable),
            ("202", ExtensionState::Unavailable),
        ])
        .with_app_line("201", "alice.example.global")
        .with_do_not_disturb("201");
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), member("202", 1)],
        ));
        assert!(offers(&queue.join(CALLER, at(T0), &resting)).is_empty());
        // And an agent with an app whose phone is on a call is busy, as the phone says.
        let busy = states(&[
            ("201", ExtensionState::Busy),
            ("202", ExtensionState::Unavailable),
        ])
        .with_app_line("201", "alice.example.global");
        assert_eq!(
            agent_state(&busy, &ExtensionId::from("201")),
            ExtensionState::Busy
        );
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
            agent: QueueAgent::Extension(ExtensionId::from("201"))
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
        queue.agent_call_ended(
            &QueueAgent::Extension(ExtensionId::from("201")),
            CALLER,
            later(at(T0), 60),
            &directory,
        );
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
        queue.agent_call_ended(
            &QueueAgent::Extension(ExtensionId::from("201")),
            CALLER,
            later(at(T0), 10),
            &directory,
        );
        let actions = queue.join(SECOND_CALLER, later(at(T0), 60), &directory);
        assert_eq!(offers(&actions), vec![vec!["202"]]);
    }

    const SALES: &str = "sales";

    /// A weighted queue of 201 (70) and 202 (30), both free, with the day's answers as the directory has them.
    fn weighted_pair(answered_201: u64, answered_202: u64) -> (QueueEngine, StaticDirectory) {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ])
        .with_queue_answered_today(SALES, ExtensionId::from("201"), answered_201)
        .with_queue_answered_today(SALES, ExtensionId::from("202"), answered_202);
        let queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(
                QueueStrategy::Weighted,
                vec![
                    member("201", 1).with_weight(70),
                    member("202", 1).with_weight(30),
                ],
            ),
        );
        (queue, directory)
    }

    #[test]
    fn weighted_offers_the_member_furthest_below_its_share_of_the_days_answers() {
        // 201 is owed 70 of every 100 and has 5 of 10: below its share, so it goes next.
        let (mut queue, directory) = weighted_pair(5, 5);
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), vec![vec!["201"]]);
        // The control: with 201 already at 9 of 10 (over its 70), 202 goes next.
        let (mut queue, directory) = weighted_pair(9, 1);
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), vec![vec!["202"]]);
    }

    #[test]
    fn weighted_skips_a_member_who_is_not_free_and_counts_its_share_all_the_same() {
        let directory = states(&[
            ("201", ExtensionState::Busy),
            ("202", ExtensionState::Available),
        ])
        .with_queue_answered_today(SALES, ExtensionId::from("201"), 0)
        .with_queue_answered_today(SALES, ExtensionId::from("202"), 9);
        let mut queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(
                QueueStrategy::Weighted,
                vec![
                    member("201", 1).with_weight(70),
                    member("202", 1).with_weight(30),
                ],
            ),
        );
        // 201 is owed nearly everything and is busy: the caller goes to 202 rather than waiting for 201.
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), vec![vec!["202"]]);
    }

    #[test]
    fn weighted_serves_the_best_tier_before_any_share_is_looked_at() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ])
        .with_queue_answered_today(SALES, ExtensionId::from("201"), 50)
        .with_queue_answered_today(SALES, ExtensionId::from("202"), 0);
        let mut queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(
                QueueStrategy::Weighted,
                vec![
                    member("201", 1).with_weight(10),
                    member("202", 2).with_weight(90),
                ],
            ),
        );
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), vec![vec!["201"]]);
    }

    #[test]
    fn weighted_ties_go_to_the_member_listed_first_and_never_ring_two() {
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let mut queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(
                QueueStrategy::Weighted,
                vec![
                    member("201", 1).with_weight(50),
                    member("202", 1).with_weight(50),
                ],
            ),
        );
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), vec![vec!["201"]]);
    }

    #[test]
    fn weighted_counts_a_voice_bot_like_a_phone_and_skips_it_at_its_maximum() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]))
            .with_queue_answered_today(SALES, bot_agent(BOT), 0)
            .with_queue_answered_today(SALES, ExtensionId::from("201"), 9);
        let members = vec![
            bot_member(BOT, 1, Some(3)).with_weight(70),
            member("201", 1).with_weight(30),
        ];
        let mut queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(QueueStrategy::Weighted, members.clone()),
        );
        let actions = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&actions), vec![vec![BOT]]);
        // At its maximum of three the bot is not free, however far below its share it is.
        let full = directory.with_bot_active_calls(BOT, 3);
        let mut queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(QueueStrategy::Weighted, members),
        );
        let actions = queue.join(CALLER, at(T0), &full);
        assert_eq!(offers(&actions), vec![vec!["201"]]);
    }

    #[test]
    fn a_member_back_from_away_does_not_take_a_burst_of_calls_in_a_weighted_queue() {
        let queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(
                QueueStrategy::Weighted,
                vec![
                    member("201", 1).with_weight(50),
                    member("202", 1).with_weight(50),
                ],
            ),
        );
        let mut counts = (0u64, 0u64);
        // One call: who is offered it given who is registered, then counted as the live host counts it.
        let mut call = |state_202: ExtensionState| {
            let directory = states(&[("201", ExtensionState::Available), ("202", state_202)])
                .with_queue_answered_today(SALES, ExtensionId::from("201"), counts.0)
                .with_queue_answered_today(SALES, ExtensionId::from("202"), counts.1);
            let mut line = QueueEngine::new(QueueId::from(SALES), queue.settings().clone());
            let offered = offers(&line.join(CALLER, at(T0), &directory))
                .first()
                .and_then(|agents| agents.first())
                .map(|agent| (*agent).to_owned())
                .expect("someone is offered the call");
            let answering = QueueAgent::Extension(ExtensionId::from(offered.as_str()));
            for (agent, added) in queue.answer_credits(&answering, &directory) {
                if agent.as_str() == "201" {
                    counts.0 += added;
                } else {
                    counts.1 += added;
                }
            }
            offered
        };
        // 202 is away for six calls, and every one of them goes to 201.
        let away: Vec<String> = (0..6).map(|_| call(ExtensionState::Unavailable)).collect();
        assert!(away.iter().all(|name| name == "201"), "{away:?}");
        // Back, it is level with 201 and not six calls behind: the calls alternate, not 202 six times over.
        let back: Vec<String> = (0..6).map(|_| call(ExtensionState::Available)).collect();
        assert_eq!(back.join(" "), "201 202 201 202 201 202");
    }

    #[test]
    fn a_busy_member_is_not_credited_and_keeps_its_deficit_while_an_away_one_is() {
        let queue = QueueEngine::new(
            QueueId::from(SALES),
            settings(
                QueueStrategy::Weighted,
                vec![
                    member("201", 1).with_weight(70),
                    member("202", 1).with_weight(30),
                    member("203", 1).with_weight(35),
                ],
            ),
        );
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Busy),
            ("203", ExtensionState::Unavailable),
        ]);
        let credits =
            queue.answer_credits(&QueueAgent::Extension(ExtensionId::from("201")), &directory);
        // 201 gets a whole answer; 203, away, gets its 35/70 share of one; 202, merely busy, gets nothing.
        assert_eq!(
            credits
                .iter()
                .map(|(agent, added)| (agent.as_str().to_owned(), *added))
                .collect::<Vec<_>>(),
            vec![
                ("201".to_owned(), ANSWER_UNIT),
                ("203".to_owned(), ANSWER_UNIT / 2)
            ]
        );
        // The control: a queue that does not offer by percentage credits nobody.
        let linear = QueueEngine::new(
            QueueId::from(SALES),
            settings(QueueStrategy::Linear, vec![member("201", 1)]),
        );
        assert!(
            linear
                .answer_credits(&QueueAgent::Extension(ExtensionId::from("201")), &directory)
                .is_empty()
        );
    }

    #[test]
    fn an_agents_count_name_is_fixed_and_names_the_agent_back() {
        assert_eq!(bot_agent(BOT).count_name(), "bot:bot-a");
        assert_eq!(
            QueueAgent::Extension(ExtensionId::from("201")).count_name(),
            "ext:201"
        );
        assert_eq!(
            QueueAgent::from_count_name("ext:201"),
            Some(QueueAgent::Extension(ExtensionId::from("201")))
        );
        assert_eq!(
            QueueAgent::from_count_name("bot:bot-a"),
            Some(bot_agent(BOT))
        );
        assert_eq!(QueueAgent::from_count_name("201"), None);
        assert_eq!(count_scope(&QueueId::from(SALES)), "queue:sales");
    }

    #[test]
    fn a_member_weight_is_stored_only_when_it_is_not_the_default() {
        let plain = serde_json::to_value(member("201", 1)).expect("serialises");
        assert_eq!(
            plain,
            serde_json::json!({"extension": "201", "priority": 1, "dynamic": false})
        );
        let weighted = serde_json::to_value(member("201", 1).with_weight(70)).expect("serialises");
        assert_eq!(weighted["weight"], 70);
        let read: QueueMember =
            serde_json::from_str(r#"{"extension":"201","priority":1,"weight":30}"#).expect("reads");
        assert_eq!(read.weight, 30);
        let default: QueueMember =
            serde_json::from_str(r#"{"extension":"201","priority":1}"#).expect("reads");
        assert_eq!(default.weight, 1);
        let strategy: QueueStrategy = serde_json::from_str("\"weighted\"").expect("reads");
        assert_eq!(strategy, QueueStrategy::Weighted);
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
        queue.agent_call_ended(
            &QueueAgent::Extension(ExtensionId::from("201")),
            CALLER,
            later(at(T0), 30),
            &directory,
        );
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
                    dynamic: true,
                    ..member("201", 1)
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

    /// The queue of `members` that sends waiting callers on when nobody staffs it and admits none then.
    fn leaving_when_empty(members: Vec<QueueMember>) -> QueueEngine {
        let mut settings = settings(QueueStrategy::RingAll, members);
        settings.leave_when_empty = true;
        settings.join_when_empty = false;
        engine(settings)
    }

    #[test]
    fn a_member_on_a_break_is_offered_no_caller_and_a_break_in_another_queue_is_not_one_here() {
        let working = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        // The break is the member's alone: 202 is offered the caller, 201 is not.
        let mut queue = leaving_when_empty(vec![member("201", 1), member("202", 1)]);
        let on_a_break = working.clone().with_queue_pause("sales", "201");
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &on_a_break)),
            vec![vec!["202"]]
        );
        // The control: a break in another queue is not one here, so both are offered the caller.
        let mut other = leaving_when_empty(vec![member("201", 1), member("202", 1)]);
        let elsewhere = working.with_queue_pause("support", "201");
        assert_eq!(
            offers(&other.join(CALLER, at(T0), &elsewhere)),
            vec![vec!["201", "202"]]
        );
    }

    #[test]
    fn a_queue_whose_members_are_all_on_a_break_is_empty_and_its_callers_leave_by_the_empty_path() {
        let settings = {
            let mut settings = settings(
                QueueStrategy::RingAll,
                vec![member("201", 1), member("202", 1)],
            );
            settings.leave_when_empty = true;
            settings.join_when_empty = false;
            settings
        };
        let working = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ]);
        let everyone_on_a_break = working
            .clone()
            .with_queue_pause("sales", "201")
            .with_queue_pause("sales", "202");
        // Nobody on a break staffs it, so it admits nobody, as when everyone is logged out.
        assert!(!admits(
            &QueueId::from("sales"),
            &settings,
            &everyone_on_a_break
        ));
        // The control: with them back it admits.
        assert!(admits(&QueueId::from("sales"), &settings, &working));

        let mut queue = engine(settings);
        queue.join(
            CALLER,
            at(T0),
            &working.clone().with_queue_pause("sales", "201"),
        );
        let actions = queue.agents_changed(later(at(T0), 30), &everyone_on_a_break);
        assert!(
            actions.contains(&QueueAction::Failover {
                call: CALLER,
                reason: FailoverReason::Empty
            }),
            "{actions:?}"
        );
    }

    #[test]
    fn a_caller_keeps_waiting_while_one_member_is_on_a_break_and_another_is_logged_in_and_busy() {
        let mut queue = leaving_when_empty(vec![member("201", 1), member("202", 1)]);
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Busy),
        ])
        .with_queue_pause("sales", "201");
        // 202 is registered, not on a break and busy on a call: it staffs the queue, so the caller stays.
        let joined = queue.join(CALLER, at(T0), &directory);
        let waiting = queue.agents_changed(later(at(T0), 30), &directory);
        let gave_up = |action: &QueueAction| matches!(action, QueueAction::Failover { .. });
        assert!(!joined.iter().chain(&waiting).any(gave_up), "{waiting:?}");
        assert_eq!(offers(&joined), Vec::<Vec<&str>>::new());
    }

    #[test]
    fn a_caller_keeps_waiting_while_one_member_is_on_a_break_and_another_is_available() {
        let mut queue = leaving_when_empty(vec![member("201", 1), member("202", 1)]);
        let directory = states(&[
            ("201", ExtensionState::Available),
            ("202", ExtensionState::Available),
        ])
        .with_queue_pause("sales", "201");
        let joined = queue.join(CALLER, at(T0), &directory);
        let gave_up = |action: &QueueAction| matches!(action, QueueAction::Failover { .. });
        assert!(!joined.iter().any(gave_up), "{joined:?}");
        assert_eq!(offers(&joined), vec![vec!["202"]]);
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

    // ── voice bots as agents ────────────────────────────────────────────────────────────────────

    const BOT: &str = "bot-a";
    const OTHER_BOT: &str = "bot-b";

    fn bot_member(bot: &str, priority: u8, max_concurrent: Option<u32>) -> QueueMember {
        QueueMember::bot(bot, priority, max_concurrent)
    }

    fn bot_agent(bot: &str) -> QueueAgent {
        QueueAgent::Bot(VoiceBotId::from(bot))
    }

    fn with_bots(directory: StaticDirectory) -> StaticDirectory {
        directory.with_voice_bot(BOT).with_voice_bot(OTHER_BOT)
    }

    fn connected_to(actions: &[QueueAction]) -> Vec<&str> {
        actions
            .iter()
            .filter_map(|action| match action {
                QueueAction::Connect { agent, .. } => Some(agent.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_voice_bot_is_offered_the_caller_and_takes_the_call() {
        let directory = with_bots(StaticDirectory::new());
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![bot_member(BOT, 1, Some(2))],
        ));
        let joined = queue.join(CALLER, at(T0), &directory);
        assert_eq!(offers(&joined), vec![vec![BOT]]);
        let answered = queue.offer_answered(CALLER, bot_agent(BOT), later(at(T0), 1), &directory);
        assert_eq!(connected_to(&answered), vec![BOT]);
        assert!(queue.waiting().is_empty());
    }

    #[test]
    fn a_voice_bot_the_organisation_no_longer_has_is_not_offered_and_does_not_staff_the_queue() {
        let mut closed = settings(QueueStrategy::Linear, vec![bot_member(BOT, 1, None)]);
        closed.join_when_empty = false;
        let mut queue = engine(closed.clone());
        // The control: with the bot present the caller is offered to it.
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &with_bots(StaticDirectory::new()))),
            vec![vec![BOT]]
        );
        let mut queue = engine(closed);
        assert_eq!(
            queue.join(CALLER, at(T0), &StaticDirectory::new()),
            vec![QueueAction::Failover {
                call: CALLER,
                reason: FailoverReason::Empty
            }]
        );
    }

    #[test]
    fn a_bot_at_its_maximum_is_skipped_and_free_again_below_it() {
        let members = vec![bot_member(BOT, 1, Some(2))];
        // At the maximum on the directory's count (calls the bot holds in other flows): not offered.
        let full = with_bots(StaticDirectory::new()).with_bot_active_calls(BOT, 2);
        let mut queue = engine(settings(QueueStrategy::Linear, members.clone()));
        assert!(offers(&queue.join(CALLER, at(T0), &full)).is_empty());
        // The control: one below the maximum, the same queue offers it.
        let room = with_bots(StaticDirectory::new()).with_bot_active_calls(BOT, 1);
        let mut queue = engine(settings(QueueStrategy::Linear, members));
        assert_eq!(offers(&queue.join(CALLER, at(T0), &room)), vec![vec![BOT]]);
    }

    #[test]
    fn a_bot_takes_calls_up_to_its_maximum_and_the_next_waits_until_one_ends() {
        // The directory says the bot holds nothing, as a snapshot taken before the calls connected would:
        // the queue's own count is what stops the third call.
        let directory = with_bots(StaticDirectory::new());
        let third = CallKey(3);
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![bot_member(BOT, 1, Some(2))],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(CALLER, bot_agent(BOT), later(at(T0), 1), &directory);
        let second = queue.join(SECOND_CALLER, later(at(T0), 2), &directory);
        assert_eq!(
            offers(&second),
            vec![vec![BOT]],
            "one call held, maximum two"
        );
        queue.offer_answered(SECOND_CALLER, bot_agent(BOT), later(at(T0), 3), &directory);
        let waiting = queue.join(third, later(at(T0), 4), &directory);
        assert!(offers(&waiting).is_empty(), "two held, the maximum");
        let freed = queue.agent_call_ended(&bot_agent(BOT), CALLER, later(at(T0), 30), &directory);
        assert_eq!(
            offers(&freed),
            vec![vec![BOT]],
            "no wrap-up: the third caller is offered the moment a call ends"
        );
    }

    #[test]
    fn a_bot_has_no_wrap_up_where_a_phone_beside_it_does() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]));
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), bot_member(BOT, 1, Some(1))],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 1),
            &directory,
        );
        // The bot's call is a different caller's; both end at T0+30.
        queue.join(SECOND_CALLER, later(at(T0), 2), &directory);
        queue.offer_answered(SECOND_CALLER, bot_agent(BOT), later(at(T0), 3), &directory);
        queue.agent_call_ended(
            &QueueAgent::Extension(ExtensionId::from("201")),
            CALLER,
            later(at(T0), 30),
            &directory,
        );
        queue.agent_call_ended(
            &bot_agent(BOT),
            SECOND_CALLER,
            later(at(T0), 30),
            &directory,
        );
        let actions = queue.join(CallKey(3), later(at(T0), 31), &directory);
        assert_eq!(
            offers(&actions),
            vec![vec![BOT]],
            "201 wraps up for 15 s; the bot does not"
        );
    }

    #[test]
    fn a_bot_whose_offer_failed_is_not_offered_the_same_caller_again_but_is_offered_the_next() {
        let directory = with_bots(StaticDirectory::new());
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![bot_member(BOT, 1, None)],
        ));
        queue.join(CALLER, at(T0), &directory);
        let failed = queue.offer_failed(CALLER, later(at(T0), 1), &directory);
        assert!(
            offers(&failed).is_empty(),
            "no retry pause to wait out, so the only thing that stops a hot loop is not offering this caller again"
        );
        assert!(
            failed
                .iter()
                .all(|action| !matches!(action, QueueAction::StartTimer { after_ms, .. } if *after_ms < 180_000)),
            "and nothing is timed to look again"
        );
        let next = queue.join(SECOND_CALLER, later(at(T0), 2), &directory);
        assert!(
            offers(&next).is_empty(),
            "the second caller waits behind the first, who is at the front"
        );
    }

    #[test]
    fn a_later_caller_is_offered_to_a_bot_that_failed_an_earlier_one() {
        let directory = with_bots(StaticDirectory::new());
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![bot_member(BOT, 1, None)],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_failed(CALLER, later(at(T0), 1), &directory);
        queue.leave(CALLER, later(at(T0), 2), &directory);
        let actions = queue.join(SECOND_CALLER, later(at(T0), 3), &directory);
        assert_eq!(offers(&actions), vec![vec![BOT]]);
    }

    #[test]
    fn a_mixed_tier_offers_phones_and_bots_by_the_one_strategy() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]));
        let members = vec![member("201", 1), bot_member(BOT, 1, Some(1))];
        let mut ring_all = engine(settings(QueueStrategy::RingAll, members.clone()));
        assert_eq!(
            offers(&ring_all.join(CALLER, at(T0), &directory)),
            vec![vec!["201", BOT]]
        );
        let mut linear = engine(settings(QueueStrategy::Linear, members));
        assert_eq!(
            offers(&linear.join(CALLER, at(T0), &directory)),
            vec![vec!["201"]],
            "member order decides, whoever the member is"
        );
        let reversed = vec![bot_member(BOT, 1, Some(1)), member("201", 1)];
        let mut linear = engine(settings(QueueStrategy::Linear, reversed));
        assert_eq!(
            offers(&linear.join(CALLER, at(T0), &directory)),
            vec![vec![BOT]]
        );
    }

    #[test]
    fn a_bot_in_a_better_tier_is_tried_first_and_a_full_one_hands_the_tier_to_the_phones() {
        let members = vec![bot_member(BOT, 1, Some(1)), member("201", 2)];
        let free = with_bots(states(&[("201", ExtensionState::Available)]));
        let mut queue = engine(settings(QueueStrategy::RingAll, members.clone()));
        assert_eq!(offers(&queue.join(CALLER, at(T0), &free)), vec![vec![BOT]]);

        let full = free.clone().with_bot_active_calls(BOT, 1);
        let mut queue = engine(settings(QueueStrategy::RingAll, members));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &full)),
            vec![vec!["201"]]
        );

        // The reverse: phones in the better tier, the bot behind them.
        let members = vec![member("201", 1), bot_member(BOT, 2, Some(1))];
        let busy = with_bots(states(&[("201", ExtensionState::Busy)]));
        let mut queue = engine(settings(QueueStrategy::RingAll, members.clone()));
        assert_eq!(offers(&queue.join(CALLER, at(T0), &busy)), vec![vec![BOT]]);
        let mut queue = engine(settings(QueueStrategy::RingAll, members));
        assert_eq!(
            offers(&queue.join(CALLER, at(T0), &free)),
            vec![vec!["201"]]
        );
    }

    #[test]
    fn fewest_calls_counts_a_bots_answers_beside_a_phones() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]));
        let mut queue = engine(settings(
            QueueStrategy::FewestCalls,
            vec![member("201", 1), bot_member(BOT, 1, None)],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 1),
            &directory,
        );
        queue.agent_call_ended(
            &QueueAgent::Extension(ExtensionId::from("201")),
            CALLER,
            later(at(T0), 2),
            &directory,
        );
        let actions = queue.join(SECOND_CALLER, later(at(T0), 60), &directory);
        assert_eq!(
            offers(&actions),
            vec![vec![BOT]],
            "the bot has answered fewer"
        );
    }

    #[test]
    fn a_bot_agent_may_not_put_its_caller_back_in_its_own_queue() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]));
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![bot_member(BOT, 1, Some(2)), member("201", 2)],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(CALLER, bot_agent(BOT), later(at(T0), 1), &directory);
        assert!(queue.would_loop(CALLER));

        let refused = queue.join(CALLER, later(at(T0), 2), &directory);
        assert_eq!(
            refused,
            vec![QueueAction::Failover {
                call: CALLER,
                reason: FailoverReason::Looped
            }],
            "answered, not dropped, and never put in the line"
        );
        assert!(queue.waiting().is_empty());

        // Positive controls: another caller joins the same queue, and once the bot's call has ended the same
        // caller may join it again.
        assert!(!queue.would_loop(SECOND_CALLER));
        assert!(!offers(&queue.join(SECOND_CALLER, later(at(T0), 3), &directory)).is_empty());
        queue.agent_call_ended(&bot_agent(BOT), CALLER, later(at(T0), 10), &directory);
        assert!(!queue.would_loop(CALLER));
        assert!(
            queue
                .join(CALLER, later(at(T0), 11), &directory)
                .iter()
                .all(|action| !matches!(action, QueueAction::Failover { .. }))
        );
    }

    #[test]
    fn a_caller_with_a_phone_agent_or_another_queues_bot_may_join_this_queue() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]));
        let mut queue = engine(settings(
            QueueStrategy::Linear,
            vec![member("201", 1), bot_member(BOT, 2, None)],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(
            CALLER,
            ExtensionId::from("201"),
            later(at(T0), 1),
            &directory,
        );
        assert!(
            !queue.would_loop(CALLER),
            "a phone agent transferring the caller on is not a loop"
        );
        // A different queue's engine has never held this caller with a bot.
        let mut other = engine(settings(
            QueueStrategy::Linear,
            vec![bot_member(OTHER_BOT, 1, None)],
        ));
        assert!(!other.would_loop(CALLER));
        assert!(!offers(&other.join(CALLER, later(at(T0), 2), &directory)).is_empty());
    }

    #[test]
    fn a_bot_member_is_written_with_its_bot_and_a_phone_member_keeps_its_old_shape() {
        let phone = serde_json::to_value(member("201", 1)).expect("serialize");
        assert_eq!(
            phone,
            serde_json::json!({"extension": "201", "priority": 1, "dynamic": false})
        );
        let bot = serde_json::to_value(bot_member(BOT, 2, Some(3))).expect("serialize");
        assert_eq!(
            bot,
            serde_json::json!({"bot": BOT, "priority": 2, "dynamic": false, "max_concurrent": 3})
        );
        let back: QueueMember = serde_json::from_value(bot).expect("parse");
        assert_eq!(back, bot_member(BOT, 2, Some(3)));
        let old: QueueMember =
            serde_json::from_str(r#"{"extension":"201","priority":1}"#).expect("an older record");
        assert_eq!(old, member("201", 1));
    }

    #[test]
    fn a_member_must_be_exactly_one_kind_of_agent() {
        for refused in [
            r#"{"priority":1}"#,
            r#"{"extension":"201","bot":"bot-a","priority":1}"#,
            r#"{"extension":"201","priority":1,"max_concurrent":2}"#,
            r#"{"bot":"bot-a","priority":1,"dynamic":true}"#,
        ] {
            assert!(
                serde_json::from_str::<QueueMember>(refused).is_err(),
                "{refused} must be refused"
            );
        }
    }

    #[test]
    fn a_bot_member_is_a_reference_to_the_bot_and_lets_callers_join() {
        let sales = settings(QueueStrategy::Linear, vec![bot_member(BOT, 1, None)]);
        let bot = VoiceBotId::from(BOT);
        assert_eq!(sales.references()[0], Reference::VoiceBot(&bot));
        let mut closed = sales;
        closed.join_when_empty = false;
        let id = QueueId::from("sales");
        assert!(admits(&id, &closed, &with_bots(StaticDirectory::new())));
        assert!(!admits(&id, &closed, &StaticDirectory::new()));
    }

    #[test]
    fn the_engine_holds_nothing_once_every_call_has_come_and_gone() {
        let directory = with_bots(states(&[("201", ExtensionState::Available)]));
        let mut queue = engine(settings(
            QueueStrategy::RingAll,
            vec![member("201", 1), bot_member(BOT, 1, Some(2))],
        ));
        queue.join(CALLER, at(T0), &directory);
        queue.offer_answered(CALLER, bot_agent(BOT), later(at(T0), 1), &directory);
        queue.join(SECOND_CALLER, later(at(T0), 2), &directory);
        queue.offer_answered(
            SECOND_CALLER,
            ExtensionId::from("201"),
            later(at(T0), 3),
            &directory,
        );
        queue.join(CallKey(3), later(at(T0), 4), &directory);
        queue.leave(CallKey(3), later(at(T0), 5), &directory);
        queue.agent_call_ended(&bot_agent(BOT), CALLER, later(at(T0), 10), &directory);
        queue.agent_call_ended(
            &QueueAgent::Extension(ExtensionId::from("201")),
            SECOND_CALLER,
            later(at(T0), 11),
            &directory,
        );
        assert!(queue.waiting().is_empty());
        assert!(
            queue
                .agents
                .values()
                .all(|state| state.talking.is_empty() && state.offered_to.is_none())
        );
        assert!(
            queue
                .timers
                .values()
                .all(|purpose| matches!(purpose, TimerPurpose::Recheck)),
            "only a recheck may be left timed: {:?}",
            queue.timers
        );
    }

    fn started_timers(actions: &[QueueAction]) -> Vec<u64> {
        actions
            .iter()
            .filter_map(|action| match action {
                QueueAction::StartTimer { after_ms, .. } => Some(*after_ms),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_caller_resumed_on_a_new_owner_is_not_given_the_hold_music_again() {
        let directory = states(&[("201", ExtensionState::Available)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        let actions = queue.join_resumed(CALLER, at(T0), &directory, 60_000);
        // The music is still playing where the caller is, and starting it again would gap it.
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, QueueAction::StartHoldMusic { .. })),
            "{actions:?}"
        );
        // The control: it is still offered to the free agent, and a caller who is new does get the music.
        assert_eq!(offers(&actions), vec![vec!["201"]]);
        let mut fresh = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        assert!(
            fresh
                .join(CALLER, at(T0), &directory)
                .iter()
                .any(|action| matches!(action, QueueAction::StartHoldMusic { .. }))
        );
    }

    #[test]
    fn a_resumed_caller_waits_only_what_is_left_of_the_maximum() {
        let directory = states(&[("201", ExtensionState::Busy)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        let actions = queue.join_resumed(CALLER, at(T0), &directory, 100_000);
        // 180 s maximum, 100 s already waited.
        assert!(started_timers(&actions).contains(&80_000), "{actions:?}");
        let timer = timer_for(&actions, 80_000);
        let fired = queue.timer_fired(timer, later(at(T0), 80), &directory);
        assert!(fired.contains(&QueueAction::Failover {
            call: CALLER,
            reason: FailoverReason::MaxWait
        }));
        // The control: a caller who is new waits the whole 180 s.
        let mut fresh = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        assert!(started_timers(&fresh.join(CALLER, at(T0), &directory)).contains(&180_000));
    }

    #[test]
    fn a_caller_who_had_already_waited_the_maximum_fails_over_at_once_when_resumed() {
        let directory = states(&[("201", ExtensionState::Busy)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        let actions = queue.join_resumed(CALLER, at(T0), &directory, 500_000);
        let timer = timer_for(&actions, 0);
        let fired = queue.timer_fired(timer, at(T0), &directory);
        assert!(fired.contains(&QueueAction::Failover {
            call: CALLER,
            reason: FailoverReason::MaxWait
        }));
    }

    #[test]
    fn a_resumed_caller_takes_the_place_their_original_join_time_gives_them() {
        // Nobody is free, so nobody holds an offer and the order is the line's alone.
        let directory = states(&[("201", ExtensionState::Busy)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        queue.join(CallKey(10), later(at(T0), 30), &directory);
        queue.join(CallKey(11), later(at(T0), 31), &directory);
        // Waited 25 s as of T0+40, so it joined at T0+15: ahead of both.
        queue.join_resumed(CallKey(12), later(at(T0), 40), &directory, 25_000);
        // Waited 5 s as of T0+40, so it joined at T0+35: behind both.
        queue.join_resumed(CallKey(13), later(at(T0), 40), &directory, 5_000);
        assert_eq!(
            queue.waiting(),
            vec![CallKey(12), CallKey(10), CallKey(11), CallKey(13)]
        );
    }

    #[test]
    fn a_resumed_caller_never_takes_the_front_from_a_caller_being_offered() {
        let directory = states(&[("201", ExtensionState::Available)]);
        let mut queue = engine(settings(QueueStrategy::Linear, vec![member("201", 1)]));
        let first = queue.join(CallKey(10), later(at(T0), 30), &directory);
        assert_eq!(offers(&first), vec![vec!["201"]]);
        // Joined earlier than the caller at the front, but the front is already ringing an agent.
        queue.join_resumed(CallKey(11), later(at(T0), 40), &directory, 30_000);
        assert_eq!(queue.waiting(), vec![CallKey(10), CallKey(11)]);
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
