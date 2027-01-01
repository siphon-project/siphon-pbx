//! What a flow can look up about the PBX around it.
//!
//! The validator asks whether a flow's references exist; the executor asks for schedules, toggle
//! states and extension availability while a call runs. In production the core crate answers from
//! Postgres; the simulator and the tests use [`StaticDirectory`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::ids::{
    AnnouncementEndpointId, ExtensionId, FlowId, MailboxId, PromptId, QueueId, ScheduleId,
    ToggleId, TransferDestinationName, TrunkId, VoiceBotId,
};
use crate::model::FlowDirection;
use crate::numbers::NumberPlan;
use crate::queue::{QueueAgent, QueueSettings};
use crate::schedule::{Schedule, ScheduleOverride};

/// The default longest voicemail message, in seconds, when a mailbox does not set its own.
pub const DEFAULT_VOICEMAIL_MAX_SECS: u32 = 180;

/// Whether an extension can take a call right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionState {
    /// Registered and free.
    Available,
    /// Registered, on a call.
    Busy,
    /// Not registered, or on do-not-disturb.
    Unavailable,
}

/// How long an extension rings before its no-answer forward is taken, when it was not told otherwise.
pub const DEFAULT_FORWARD_NO_ANSWER_SECS: u16 = 20;

/// The shortest and longest an extension may be told to ring before its no-answer forward is taken.
pub const FORWARD_NO_ANSWER_SECS: std::ops::RangeInclusive<u16> = 5..=180;

/// Where an extension sends its calls on: another extension of the organisation, or a number outside.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum ForwardTarget {
    /// Another extension of the same organisation, rung as any ring is: its own do-not-disturb and
    /// forwards apply to the call.
    Extension { extension: ExtensionId },
    /// A number outside, in international form (`+` and the digits), placed through the organisation's
    /// outbound trunks. Never an extension: a number is told from one by its leading `+`.
    Number { number: String },
}

impl ForwardTarget {
    /// How the target is kept in the one text column it is stored in, and typed in the console: the
    /// extension's number, or the outside number with its `+`.
    pub fn as_text(&self) -> &str {
        match self {
            Self::Extension { extension } => extension.as_str(),
            Self::Number { number } => number,
        }
    }

    /// What the target is called in a trace line.
    pub fn describe(&self) -> String {
        match self {
            Self::Extension { extension } => format!("extension {extension}"),
            Self::Number { number } => number.clone(),
        }
    }
}

/// What an extension does with a call it is rung for, beyond ringing its phone. Each forward is
/// independent: any of the three may be set without the others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forwarding {
    /// Every call, without ringing the phone. Wins over the other two.
    #[serde(default)]
    pub always: Option<ForwardTarget>,
    /// A call that finds the phone on another call.
    #[serde(default)]
    pub busy: Option<ForwardTarget>,
    /// A call the phone rang for [`Self::no_answer_seconds`] without being answered, or could not be
    /// rung at all (nothing registered).
    #[serde(default)]
    pub no_answer: Option<ForwardTarget>,
    /// How long the phone rings before the no-answer forward is taken. When the extension has a no-answer
    /// forward this is the ring time, whatever the flow block ringing it says.
    #[serde(default = "default_no_answer_seconds")]
    pub no_answer_seconds: u16,
}

fn default_no_answer_seconds() -> u16 {
    DEFAULT_FORWARD_NO_ANSWER_SECS
}

impl Default for Forwarding {
    fn default() -> Self {
        Self {
            always: None,
            busy: None,
            no_answer: None,
            no_answer_seconds: DEFAULT_FORWARD_NO_ANSWER_SECS,
        }
    }
}

impl Forwarding {
    /// Whether any forward is set.
    pub fn is_set(&self) -> bool {
        self.always.is_some() || self.busy.is_some() || self.no_answer.is_some()
    }
}

/// The numbers an organisation owns, as the blocks of consecutive numbers they are held in.
///
/// Held as the numbers' own values, the form [`crate::model::NumericNumber`] reads a number as and the
/// database stores a block in, with adjoining blocks merged: a block of a flow's claim spanning two of the
/// organisation's blocks that touch is covered, as the numbers in it are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnedNumbers {
    /// Sorted, inclusive at both ends, and neither overlapping nor touching.
    spans: Vec<(i64, i64)>,
}

impl OwnedNumbers {
    /// The numbers held in these blocks, each given as its first and last value, both included.
    pub fn new(blocks: impl IntoIterator<Item = (i64, i64)>) -> Self {
        let mut blocks: Vec<(i64, i64)> = blocks.into_iter().collect();
        blocks.sort_unstable();
        let mut spans: Vec<(i64, i64)> = Vec::with_capacity(blocks.len());
        for (first, last) in blocks {
            match spans.last_mut() {
                Some((_, held_last)) if first <= held_last.saturating_add(1) => {
                    *held_last = (*held_last).max(last);
                }
                _ => spans.push((first, last)),
            }
        }
        Self { spans }
    }

    /// Whether every number from `first` to `last`, both included, is owned.
    pub fn covers(&self, first: i64, last: i64) -> bool {
        self.spans
            .iter()
            .any(|(held_first, held_last)| *held_first <= first && last <= *held_last)
    }

    /// Whether `number`, as a dialled number is written, is owned. `None` for a number the list cannot hold
    /// (see [`crate::model::NumericNumber::parse`]): a short number, or one with a leading `0`.
    pub fn owns(&self, number: &str) -> Option<bool> {
        let number = crate::model::NumericNumber::parse(number)?;
        Some(self.covers(number.value, number.value))
    }
}

/// Read-only access to the configuration and live state a flow depends on.
pub trait Directory {
    /// Whether the extension exists.
    fn has_extension(&self, extension: &ExtensionId) -> bool;
    /// The extension's own name ("Front desk"), when it has one. A call's history names the phone it rang
    /// with it.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no name" for everybody, and the history would name nobody.
    fn extension_name(&self, extension: &ExtensionId) -> Option<&str>;
    /// Whether the extension can take a call right now. Unknown extensions are unavailable.
    fn extension_state(&self, extension: &ExtensionId) -> ExtensionState;
    /// Whether the extension is registered and free.
    fn extension_available(&self, extension: &ExtensionId) -> bool {
        self.extension_state(extension) == ExtensionState::Available
    }
    /// The prompt's playing time in milliseconds, or `None` if it is not in the announcement
    /// library.
    fn prompt_duration_ms(&self, prompt: &PromptId) -> Option<u64>;
    /// Whether the prompt exists in the announcement library.
    fn has_prompt(&self, prompt: &PromptId) -> bool {
        self.prompt_duration_ms(prompt).is_some()
    }
    /// Whether the mailbox exists.
    fn has_mailbox(&self, mailbox: &MailboxId) -> bool;
    /// The mailbox that belongs to this extension, if it still has one. Every extension has a mailbox
    /// of its own unless an administrator took it away, so `None` means a caller sent to its owner's
    /// mailbox has nowhere to leave a message.
    ///
    /// Required rather than defaulted, as [`Directory::number_plan`] is: a wrapper that forwards the
    /// other methods and forgets this one would answer `None` for everybody, and every call that rang
    /// a phone would end without the message it was about to leave.
    fn extension_mailbox(&self, extension: &ExtensionId) -> Option<MailboxId>;
    /// The mailbox's own greeting, if it has one.
    fn mailbox_greeting(&self, mailbox: &MailboxId) -> Option<PromptId>;
    /// The longest message the mailbox accepts, in seconds.
    fn mailbox_max_secs(&self, mailbox: &MailboxId) -> u32;
    /// The schedule, if it exists.
    fn schedule(&self, schedule: &ScheduleId) -> Option<&Schedule>;
    /// The schedule's manual override, if one is set.
    fn schedule_override(&self, schedule: &ScheduleId) -> Option<ScheduleOverride>;
    /// Whether the toggle exists.
    fn has_toggle(&self, toggle: &ToggleId) -> bool;
    /// Whether the toggle is switched on.
    fn toggle_on(&self, toggle: &ToggleId) -> bool;
    /// The queue's settings, if it exists.
    fn queue(&self, queue: &QueueId) -> Option<&QueueSettings>;
    /// Whether a dynamic member is logged in to the queue.
    fn queue_member_logged_in(&self, queue: &QueueId, extension: &ExtensionId) -> bool;
    /// Whether a member is on a break: in the queue, and offered no caller until it is over.
    fn queue_member_paused(&self, queue: &QueueId, extension: &ExtensionId) -> bool;
    /// How many of the queue's calls `agent` has answered today, in the organisation's own day.
    ///
    /// What a queue that offers by percentage ([`crate::queue::QueueStrategy::Weighted`]) judges each agent's
    /// share by; no other strategy reads it. A directory reads it from wherever the answers are counted (the
    /// database, for a live queue; the simulator's ledger) and an agent it knows nothing about has answered none.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "none" for every agent, and a queue split 70/30 would hand every
    /// call to whoever is listed first while the simulator showed the split.
    fn queue_answered_today(&self, queue: &QueueId, agent: &QueueAgent) -> u64;
    /// Whether the trunk exists. The flow only names one; how it connects is the adapter's business.
    fn has_trunk(&self, trunk: &TrunkId) -> bool;
    /// Whether the trunk takes numbers shaped like the organisation's own extensions, for linking to
    /// another phone system. A number the dialling plan reads as an extension is placed only over a
    /// trunk that does.
    ///
    /// Required rather than defaulted: a wrapper that forgets it would answer `false` and quietly refuse
    /// every such call, or `true` and send them to every carrier.
    fn trunk_carries_extensions(&self, trunk: &TrunkId) -> bool;
    /// Whether `number` is one of the organisation's business numbers that can place calls to WhatsApp users:
    /// bound to WhatsApp, with the SIP password Meta issued for it stored. A dial out to WhatsApp naming any
    /// other number takes `no_route`, and the validator says so beforehand.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forgot it
    /// would answer "no" and refuse every call to WhatsApp, or "yes" and place calls that cannot authenticate.
    fn whatsapp_number_places_calls(&self, number: &str) -> bool;
    /// How the organisation's people dial, or `None` until an administrator has said. Without it a
    /// dialled number cannot be placed in a country, so every destination reads as `other`.
    ///
    /// Required rather than defaulted: a wrapper that forwards the other methods and forgets this one
    /// would quietly answer `None`, and every call would leave by the same port.
    fn number_plan(&self) -> Option<&NumberPlan>;
    /// The numbers the organisation owns, or `None` until a directory has been told: a flow may claim only
    /// numbers in this list, and `None` is a directory that was never given one (a bare unit-test
    /// directory), for which the claim is not checked.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer `None`, and the editor, the simulator and the copilot would
    /// accept a claim the server refuses at publish.
    fn owned_numbers(&self) -> Option<&OwnedNumbers>;
    /// Every voice bot the organisation has.
    ///
    /// Enumerated rather than only checked for existence, which is how the other references work, because
    /// the rule for a block that names no bot turns on *how many* there are rather than on whether one
    /// exists. [`choose_voice_bot`] is that rule; nothing else should count this set itself.
    ///
    /// Required rather than defaulted for the same reason as [`Directory::number_plan`]: a wrapper that
    /// forwards the other methods and forgets this one would answer "none", and every call reaching a
    /// voice block would take its unavailable port.
    fn voice_bots(&self) -> &BTreeSet<VoiceBotId>;
    /// The voice bot the deployment's operator provides for every organisation, if one is set.
    ///
    /// **Not one of the organisation's bots**, and never in [`Directory::voice_bots`]: a flow cannot name
    /// it by its id, an administrator cannot change it, and [`Directory::has_voice_bot`] does not answer for
    /// it. It is reached only through [`choose_voice_bot`], by a block that names no bot in an organisation
    /// that has none of its own, or that names the reserved `"operator"` value.
    ///
    /// Required rather than defaulted, for the reason [`Directory::voice_bots`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "none", and every such call would take its unavailable port
    /// while the simulator said it reached the bot.
    fn deployment_voice_bot(&self) -> Option<&VoiceBotId>;
    /// Whether the deployment's operator lets organisations use voice bots of their own. When it does not,
    /// [`choose_voice_bot`] hands every voice block to [`Directory::deployment_voice_bot`], whatever bot the
    /// block names.
    ///
    /// Required rather than defaulted, for the reason [`Directory::voice_bots`] is: a wrapper that forwarded
    /// the rest and forgot this would answer one way for every organisation, and either the simulator would
    /// show calls reaching a bot the live call never reaches, or the reverse.
    fn organisations_may_add_bots(&self) -> bool;
    /// How many calls this voice bot holds right now, in whichever flow or queue gave them to it.
    ///
    /// The one count a bot's maximum is judged by, both in a voice block's pool and as a queue's agent, so the
    /// two cannot disagree about whether the bot is full. A directory reads it from wherever the live calls
    /// are counted (the pools' places in the database); a bot it knows nothing about holds none.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "none" for every bot, and a bot at its maximum would be offered
    /// another call.
    fn bot_active_calls(&self, bot: &VoiceBotId) -> u32;
    /// Whether the organisation has this voice bot.
    fn has_voice_bot(&self, bot: &VoiceBotId) -> bool {
        self.voice_bots().contains(bot)
    }
    /// Whether ringing this extension rings a Microsoft Teams user rather than a phone: the organisation
    /// has bound the extension to a Teams user's number. Such an extension rings Teams only.
    ///
    /// A live call needs it to know which way to ring, and a queue to count such an agent as reachable
    /// although no phone of theirs is registered here.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no Teams user anywhere", and a call would then ring a desk
    /// address nobody registers at instead of the Teams user the extension belongs to.
    fn rings_teams(&self, extension: &ExtensionId) -> bool;
    /// The Arnacon identity bound to this extension, whose app is rung beside the extension's phones
    /// whenever the extension is rung. `None` for an extension with no app. Read whether or not this
    /// deployment runs an app listener: the live call decides whether it can reach the app.
    ///
    /// Required rather than defaulted, for the reason [`Directory::rings_teams`] is: a wrapper that forwarded
    /// the rest and forgot this would silently never ring anyone's app.
    fn app_identity(&self, extension: &ExtensionId) -> Option<&str>;
    /// Whether the extension has an IMS line: its calls are carried by an IMS core, which also owns the
    /// breakout for a call forwarded to a number outside. Such an extension's forward to a number needs no
    /// trunk of the organisation's own, so the executor places it without one and the backend decides where
    /// it leaves.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no IMS line anywhere", and every forward from one on a
    /// deployment with no trunk would fail as unreachable.
    fn extension_has_ims_line(&self, extension: &ExtensionId) -> bool;
    /// Whether the organisation lists this transfer destination. A voice block that narrows its bot to a
    /// name the organisation does not list is refused at publish.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no such destination" for every name, and every flow narrowing a
    /// bot would be refused although the organisation lists what it names.
    fn has_transfer_destination(&self, name: &TransferDestinationName) -> bool;
    /// Whether the organisation has this announcement endpoint. A remote announcement naming one it does
    /// not have is refused at publish.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no such endpoint" for every id, and every remote announcement
    /// would be refused although the organisation has what it names.
    fn has_announcement_endpoint(&self, endpoint: &AnnouncementEndpointId) -> bool;
    /// The number a call placed from this extension shows the called party, when the organisation has set
    /// one: one of its own numbers. `None` is an extension with none, whose calls show the trunk's own.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "none" for every extension, and every call a phone placed
    /// would show the trunk's number while the extension's page says otherwise.
    fn extension_outbound_caller_id(&self, extension: &ExtensionId) -> Option<&str>;
    /// Whether the extension is on do-not-disturb: its phone is not rung, whatever it is registered as.
    /// [`Directory::extension_state`] reads such an extension as unavailable, so a status block, a queue and
    /// a ring group all leave it alone; a ring of that one extension also takes its `unavailable` port at
    /// once instead of ringing.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "never", and every call would ring a phone its owner switched off.
    fn extension_do_not_disturb(&self, extension: &ExtensionId) -> bool;
    /// Whether the extension rejects calls from anonymous callers (TS 24.611 anonymous communication
    /// rejection): a call placed to it whose caller withheld their identity is refused `433 Anonymity
    /// Disallowed`, before its forwards and do-not-disturb are read.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "never", and an extension that rejects anonymous callers would
    /// ring for them while its page says otherwise.
    fn extension_rejects_anonymous(&self, extension: &ExtensionId) -> bool;
    /// What the extension forwards its calls to, when it forwards any.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "none", and no call would ever be forwarded.
    fn extension_forwarding(&self, extension: &ExtensionId) -> Option<&Forwarding>;
    /// The trunks a call forwarded to a number outside, or dialled out over every outbound trunk, is placed
    /// through, in the order they are tried: every trunk of the organisation that carries calls out. The
    /// first that takes the call wins.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no trunk", and every forward to a number would fail as
    /// unreachable.
    fn forwarding_trunks(&self) -> &[TrunkId];
    /// Whether `number` is one of the numbers assigned to `trunk`: the numbers the carrier delivers to the
    /// organisation over it and lets it present. A number that cannot be held in the list (a short one) is
    /// assigned to none.
    ///
    /// Required rather than defaulted, for the reason [`Directory::forwarding_trunks`] is: a wrapper that
    /// forgot it would answer "no", and a called-number caller ID would quietly fall back on every call.
    fn trunk_owns_number(&self, trunk: &TrunkId, number: &str) -> bool;
    /// What the organisation's other flows are, as a go-to-flow block needs to know: whether this one exists,
    /// which way its calls go and whether a version of it is live. `None` for a flow the organisation does not
    /// have. A go-to-flow block naming one it does not have, or one that goes the other way, is refused at
    /// publish.
    ///
    /// Required rather than defaulted, for the reason [`Directory::number_plan`] is: a wrapper that forwarded
    /// the rest and forgot this would answer "no such flow" for every id, and every go-to-flow block would be
    /// refused although the organisation has what it names.
    fn flow(&self, flow: &FlowId) -> Option<FlowListing>;
}

/// One of the organisation's flows, as another flow's go-to-flow block sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowListing {
    /// Which way its calls go, from its draft's entry block.
    pub direction: FlowDirection,
    /// Whether a published version is live. A call is handed to the live version, so a flow that has none
    /// is one a call handed to it cannot enter.
    pub live: bool,
}

/// Which bot a voice block hands the caller to, or why it hands them to none.
///
/// **This is the whole of the rule, and it has exactly one implementation on purpose.** The validator
/// turns the three refusals into issues on the canvas and the executor turns them into the block's
/// `unavailable` port, so a flow the editor accepts is a flow the executor can run and the two cannot
/// drift apart. Two validators giving opposite answers to one question is a fault this codebase has
/// already paid for once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceBotChoice {
    /// Hand the caller to this bot, one of the organisation's own.
    This(VoiceBotId),
    /// Hand the caller to the bot the deployment's operator provides. Only ever the answer for a block that
    /// names no bot in an organisation with none of its own; the call goes to it exactly as it would to one
    /// of the organisation's, and the variant exists so a trace and a test can say which it was.
    ProvidedByOperator(VoiceBotId),
    /// The block names a bot the organisation does not have.
    ///
    /// Deleting a bot a flow names is refused, so this is the narrow case of a delete racing a call
    /// already under way rather than the ordinary one — but it is answered rather than assumed away.
    Gone(VoiceBotId),
    /// The block names no bot, the organisation has none, and the operator provides none either. The
    /// ordinary state of a deployment that does not use voice bots.
    NothingConfigured,
    /// The operator lets organisations use only the bot it provides, and it provides none at the moment.
    /// The setting is a column of the operator's own bot, and removing that bot is refused while the setting
    /// is off, so a live call cannot normally see this; it is answered rather than assumed away.
    OperatorBotRequiredButNoneProvided,
    /// The block names no bot and the organisation has several, so which one is not a question the flow
    /// answers. Carries how many there are, because that is what the author needs to be told.
    Ambiguous(usize),
    /// The block names the operator's bot outright (`"operator"`) and the deployment provides none. Unlike
    /// [`VoiceBotChoice::NothingConfigured`] the author asked for something specific that is not there, so
    /// the validator refuses it at publish, and a call that meets it later (the operator's bot removed
    /// since) takes the block's `unavailable` port, as a named bot that is gone does.
    OperatorBotNamedButNoneProvided,
}

/// Which bot a voice block's `bot` field names.
///
/// A block that names one gets that bot, and nothing else: a named bot that is gone resolves to
/// [`VoiceBotChoice::Gone`] and never quietly to another, because a call that reached a different bot
/// than the flow says would be worse than a call that reached none.
///
/// A block that names none — every voice block published before a flow could say which — resolves to the
/// organisation's bot **while it has exactly one**. That is what keeps those versions working unchanged,
/// and it stops meaning anything the moment there are two, which is the point: an organisation cannot end
/// up with calls going to whichever bot happened to be created first.
///
/// **The operator's bot is the last resort, and only for an organisation with none of its own.** A block
/// naming none in an organisation with no bot resolves to the bot the deployment provides, when there is
/// one; with none, it resolves to nothing, which is what it always did. The organisation's own bots always
/// come first: one of them is the answer while there is exactly one, and with several the block is
/// ambiguous whatever the operator provides, because an organisation that set up two bots has said it
/// chooses, and quietly sending the call somewhere neither of them is would be a third answer nobody chose.
/// A block that names a bot never reaches the operator's, including when the bot it names is gone.
///
/// **A block may name the operator's bot outright**, with the reserved value `"operator"`
/// ([`crate::ids::OPERATOR_VOICE_BOT`]). That resolves to the bot the deployment provides whatever bots the
/// organisation has of its own, which is what lets an organisation add a bot for calls it places without
/// taking its inbound flows off the operator's. With no operator bot it is
/// [`VoiceBotChoice::OperatorBotNamedButNoneProvided`], never quietly one of the organisation's.
///
/// **Except when the operator says organisations may not add bots of their own.** Then every voice block
/// resolves to the operator's bot, whatever it names and whatever bots the organisation still has stored:
/// decided here, at call time, so nothing an organisation does or did can take its calls off the operator's
/// bot. With that setting off and no operator bot, there is nothing the block may reach, and it says so.
pub fn choose_voice_bot(named: Option<&VoiceBotId>, directory: &dyn Directory) -> VoiceBotChoice {
    if named.is_some_and(VoiceBotId::is_operator) {
        return match directory.deployment_voice_bot() {
            Some(provided) => VoiceBotChoice::ProvidedByOperator(provided.clone()),
            None => VoiceBotChoice::OperatorBotNamedButNoneProvided,
        };
    }
    if !directory.organisations_may_add_bots() {
        return match directory.deployment_voice_bot() {
            Some(provided) => VoiceBotChoice::ProvidedByOperator(provided.clone()),
            None => VoiceBotChoice::OperatorBotRequiredButNoneProvided,
        };
    }
    match named {
        Some(bot) if directory.has_voice_bot(bot) => VoiceBotChoice::This(bot.clone()),
        Some(bot) => VoiceBotChoice::Gone(bot.clone()),
        None => {
            let bots = directory.voice_bots();
            let mut found = bots.iter();
            match (found.next(), found.next()) {
                (Some(only), None) => VoiceBotChoice::This(only.clone()),
                (None, _) => match directory.deployment_voice_bot() {
                    Some(provided) => VoiceBotChoice::ProvidedByOperator(provided.clone()),
                    None => VoiceBotChoice::NothingConfigured,
                },
                (Some(_), Some(_)) => VoiceBotChoice::Ambiguous(bots.len()),
            }
        }
    }
}

/// A mailbox as the flow sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailboxSettings {
    pub greeting: Option<PromptId>,
    pub max_secs: Option<u32>,
}

/// An in-memory [`Directory`], built up with its `with_*` methods.
#[derive(Debug, Clone, Default)]
pub struct StaticDirectory {
    extensions: BTreeMap<ExtensionId, ExtensionState>,
    extension_mailboxes: BTreeMap<ExtensionId, MailboxId>,
    extension_names: BTreeMap<ExtensionId, String>,
    prompts: BTreeMap<PromptId, u64>,
    mailboxes: BTreeMap<MailboxId, MailboxSettings>,
    schedules: BTreeMap<ScheduleId, Schedule>,
    schedule_overrides: BTreeMap<ScheduleId, ScheduleOverride>,
    toggles: BTreeMap<ToggleId, bool>,
    queues: BTreeMap<QueueId, QueueSettings>,
    queue_logins: BTreeSet<(QueueId, ExtensionId)>,
    queue_pauses: BTreeSet<(QueueId, ExtensionId)>,
    queue_answered: BTreeMap<(QueueId, QueueAgent), u64>,
    trunks: BTreeSet<TrunkId>,
    trunks_carrying_extensions: BTreeSet<TrunkId>,
    /// The business numbers that can place calls to WhatsApp users, E.164.
    whatsapp_calling: BTreeSet<String>,
    number_plan: Option<NumberPlan>,
    owned_numbers: Option<OwnedNumbers>,
    voice_bots: BTreeSet<VoiceBotId>,
    bot_active_calls: BTreeMap<VoiceBotId, u32>,
    deployment_voice_bot: Option<VoiceBotId>,
    /// Inverted so the derived default is the setting's own default: organisations may add bots.
    operator_bot_only: bool,
    teams_lines: BTreeSet<ExtensionId>,
    app_lines: BTreeMap<ExtensionId, String>,
    ims_lines: BTreeSet<ExtensionId>,
    transfer_destinations: BTreeSet<TransferDestinationName>,
    announcement_endpoints: BTreeSet<AnnouncementEndpointId>,
    extension_outbound_caller_ids: BTreeMap<ExtensionId, String>,
    do_not_disturb: BTreeSet<ExtensionId>,
    withhold_caller_id: BTreeSet<ExtensionId>,
    reject_anonymous: BTreeSet<ExtensionId>,
    forwarding: BTreeMap<ExtensionId, Forwarding>,
    forwarding_trunks: Vec<TrunkId>,
    trunk_numbers: BTreeMap<TrunkId, OwnedNumbers>,
    flows: BTreeMap<FlowId, FlowListing>,
}

impl StaticDirectory {
    /// An empty directory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an extension that is either available or unavailable.
    pub fn with_extension(self, extension: impl Into<ExtensionId>, available: bool) -> Self {
        let state = if available {
            ExtensionState::Available
        } else {
            ExtensionState::Unavailable
        };
        self.with_extension_state(extension, state)
    }

    /// Add an extension in a given state.
    pub fn with_extension_state(
        mut self,
        extension: impl Into<ExtensionId>,
        state: ExtensionState,
    ) -> Self {
        self.extensions.insert(extension.into(), state);
        self
    }

    /// Give an extension its own name.
    pub fn with_extension_name(
        mut self,
        extension: impl Into<ExtensionId>,
        name: impl Into<String>,
    ) -> Self {
        self.extension_names.insert(extension.into(), name.into());
        self
    }

    /// Add a queue.
    pub fn with_queue(mut self, id: impl Into<QueueId>, settings: QueueSettings) -> Self {
        self.queues.insert(id.into(), settings);
        self
    }

    /// Log a dynamic member in to a queue.
    pub fn with_queue_login(
        mut self,
        queue: impl Into<QueueId>,
        extension: impl Into<ExtensionId>,
    ) -> Self {
        self.queue_logins.insert((queue.into(), extension.into()));
        self
    }

    /// Put a member of a queue on a break.
    pub fn with_queue_pause(
        mut self,
        queue: impl Into<QueueId>,
        extension: impl Into<ExtensionId>,
    ) -> Self {
        self.queue_pauses.insert((queue.into(), extension.into()));
        self
    }

    /// Add a prompt with its playing time in milliseconds (the simulator uses it for timing).
    pub fn with_prompt(mut self, prompt: impl Into<PromptId>, duration_ms: u64) -> Self {
        self.prompts.insert(prompt.into(), duration_ms);
        self
    }

    /// Give an extension the mailbox of its own. The mailbox itself is added with
    /// [`StaticDirectory::with_mailbox`], as any other is.
    pub fn with_extension_mailbox(
        mut self,
        extension: impl Into<ExtensionId>,
        mailbox: impl Into<MailboxId>,
    ) -> Self {
        self.extension_mailboxes
            .insert(extension.into(), mailbox.into());
        self
    }

    /// Add a mailbox.
    pub fn with_mailbox(
        mut self,
        mailbox: impl Into<MailboxId>,
        settings: MailboxSettings,
    ) -> Self {
        self.mailboxes.insert(mailbox.into(), settings);
        self
    }

    /// Add a schedule.
    pub fn with_schedule(mut self, id: impl Into<ScheduleId>, schedule: Schedule) -> Self {
        self.schedules.insert(id.into(), schedule);
        self
    }

    /// Set a manual override on a schedule.
    pub fn with_schedule_override(
        mut self,
        id: impl Into<ScheduleId>,
        override_state: ScheduleOverride,
    ) -> Self {
        self.schedule_overrides.insert(id.into(), override_state);
        self
    }

    /// Add a toggle in the given position.
    pub fn with_toggle(mut self, toggle: impl Into<ToggleId>, on: bool) -> Self {
        self.toggles.insert(toggle.into(), on);
        self
    }

    /// Add a trunk to a carrier.
    pub fn with_trunk(mut self, trunk: impl Into<TrunkId>) -> Self {
        self.trunks.insert(trunk.into());
        self
    }

    /// Add a trunk to another phone system, which takes numbers shaped like extensions.
    pub fn with_trunk_carrying_extensions(mut self, trunk: impl Into<TrunkId>) -> Self {
        let trunk = trunk.into();
        self.trunks_carrying_extensions.insert(trunk.clone());
        self.trunks.insert(trunk);
        self
    }

    /// Add a business number that can place calls to WhatsApp users: bound, with its SIP password stored.
    pub fn with_whatsapp_number_placing_calls(mut self, number: impl Into<String>) -> Self {
        self.whatsapp_calling.insert(number.into());
        self
    }

    /// Say how this organisation's people dial.
    pub fn with_number_plan(mut self, plan: NumberPlan) -> Self {
        self.number_plan = Some(plan);
        self
    }

    /// Take the dialling plan away again: an organisation that has not set one up.
    pub fn without_number_plan(mut self) -> Self {
        self.number_plan = None;
        self
    }

    /// Say which numbers the organisation owns. Without it nobody has said, and a flow's claims are not held
    /// to a list ([`Directory::owned_numbers`]).
    pub fn with_owned_numbers(mut self, numbers: OwnedNumbers) -> Self {
        self.owned_numbers = Some(numbers);
        self
    }

    /// Say how many of a queue's calls `agent` has answered today.
    pub fn with_queue_answered_today(
        mut self,
        queue: impl Into<QueueId>,
        agent: impl Into<QueueAgent>,
        answered: u64,
    ) -> Self {
        self.queue_answered
            .insert((queue.into(), agent.into()), answered);
        self
    }

    /// Add a voice bot the organisation has.
    pub fn with_voice_bot(mut self, bot: impl Into<VoiceBotId>) -> Self {
        self.voice_bots.insert(bot.into());
        self
    }

    /// Say how many calls a voice bot already holds, wherever they came from.
    pub fn with_bot_active_calls(mut self, bot: impl Into<VoiceBotId>, calls: u32) -> Self {
        self.bot_active_calls.insert(bot.into(), calls);
        self
    }

    /// Set the voice bot the deployment's operator provides.
    pub fn with_deployment_voice_bot(mut self, bot: impl Into<VoiceBotId>) -> Self {
        self.deployment_voice_bot = Some(bot.into());
        self
    }

    /// Say whether organisations may use voice bots of their own (the default) or only the operator's.
    pub fn with_organisations_may_add_bots(mut self, allowed: bool) -> Self {
        self.operator_bot_only = !allowed;
        self
    }

    /// Bind an extension to a Microsoft Teams user, so ringing it rings Teams.
    pub fn with_teams_line(mut self, extension: impl Into<ExtensionId>) -> Self {
        self.teams_lines.insert(extension.into());
        self
    }

    /// Bind an extension to the app of an Arnacon `identity`, so ringing it rings the app beside its phones.
    pub fn with_app_line(
        mut self,
        extension: impl Into<ExtensionId>,
        identity: impl Into<String>,
    ) -> Self {
        self.app_lines.insert(extension.into(), identity.into());
        self
    }

    /// Give an extension an IMS line.
    pub fn with_ims_line(mut self, extension: impl Into<ExtensionId>) -> Self {
        self.ims_lines.insert(extension.into());
        self
    }

    /// Add an announcement endpoint the organisation has.
    pub fn with_announcement_endpoint(
        mut self,
        endpoint: impl Into<AnnouncementEndpointId>,
    ) -> Self {
        self.announcement_endpoints.insert(endpoint.into());
        self
    }

    /// Give an extension the number its calls out show the called party.
    pub fn with_extension_outbound_caller_id(
        mut self,
        extension: impl Into<ExtensionId>,
        caller_id: impl Into<String>,
    ) -> Self {
        self.extension_outbound_caller_ids
            .insert(extension.into(), caller_id.into());
        self
    }

    /// Mark an extension as withholding its caller ID by default (TS 24.607 originating identification
    /// restriction): its calls are anonymous unless the call itself asks to present.
    pub fn with_withhold_caller_id(mut self, extension: impl Into<ExtensionId>) -> Self {
        self.withhold_caller_id.insert(extension.into());
        self
    }

    /// Whether `extension` withholds its caller ID by default. Not a [`Directory`] question: no flow block
    /// reads it, the call's own setup does.
    pub fn withholds_caller_id(&self, extension: &ExtensionId) -> bool {
        self.withhold_caller_id.contains(extension)
    }

    /// Make an extension reject calls from anonymous callers (TS 24.611 anonymous communication rejection).
    pub fn with_reject_anonymous(mut self, extension: impl Into<ExtensionId>) -> Self {
        self.reject_anonymous.insert(extension.into());
        self
    }

    /// Put an extension on do-not-disturb.
    pub fn with_do_not_disturb(mut self, extension: impl Into<ExtensionId>) -> Self {
        self.do_not_disturb.insert(extension.into());
        self
    }

    /// Say where an extension forwards its calls.
    pub fn with_forwarding(
        mut self,
        extension: impl Into<ExtensionId>,
        forwarding: Forwarding,
    ) -> Self {
        self.forwarding.insert(extension.into(), forwarding);
        self
    }

    /// Add a trunk a forward to a number outside may go out through. Tried in the order added.
    pub fn with_forwarding_trunk(mut self, trunk: impl Into<TrunkId>) -> Self {
        self.forwarding_trunks.push(trunk.into());
        self
    }

    /// Assign numbers to a trunk: the ones it is delivered and presents.
    pub fn with_trunk_numbers(mut self, trunk: impl Into<TrunkId>, numbers: OwnedNumbers) -> Self {
        self.trunk_numbers.insert(trunk.into(), numbers);
        self
    }

    /// Add one of the organisation's flows, which a go-to-flow block may hand a call to.
    pub fn with_flow(
        mut self,
        flow: impl Into<FlowId>,
        direction: FlowDirection,
        live: bool,
    ) -> Self {
        self.flows
            .insert(flow.into(), FlowListing { direction, live });
        self
    }

    /// List one of the organisation's transfer destinations, by name.
    pub fn with_transfer_destination(mut self, name: impl Into<TransferDestinationName>) -> Self {
        self.transfer_destinations.insert(name.into());
        self
    }
}

impl Directory for StaticDirectory {
    fn has_extension(&self, extension: &ExtensionId) -> bool {
        self.extensions.contains_key(extension)
    }

    fn extension_name(&self, extension: &ExtensionId) -> Option<&str> {
        self.extension_names.get(extension).map(String::as_str)
    }

    fn extension_state(&self, extension: &ExtensionId) -> ExtensionState {
        // Do-not-disturb is read here once, so every reader of the state (a status block, a queue, a ring
        // group) agrees that such an extension cannot take a call.
        if self.do_not_disturb.contains(extension) {
            return ExtensionState::Unavailable;
        }
        self.extensions
            .get(extension)
            .copied()
            .unwrap_or(ExtensionState::Unavailable)
    }

    fn prompt_duration_ms(&self, prompt: &PromptId) -> Option<u64> {
        self.prompts.get(prompt).copied()
    }

    fn has_mailbox(&self, mailbox: &MailboxId) -> bool {
        self.mailboxes.contains_key(mailbox)
    }

    fn extension_mailbox(&self, extension: &ExtensionId) -> Option<MailboxId> {
        self.extension_mailboxes.get(extension).cloned()
    }

    fn mailbox_greeting(&self, mailbox: &MailboxId) -> Option<PromptId> {
        self.mailboxes
            .get(mailbox)
            .and_then(|settings| settings.greeting.clone())
    }

    fn mailbox_max_secs(&self, mailbox: &MailboxId) -> u32 {
        self.mailboxes
            .get(mailbox)
            .and_then(|settings| settings.max_secs)
            .unwrap_or(DEFAULT_VOICEMAIL_MAX_SECS)
    }

    fn schedule(&self, schedule: &ScheduleId) -> Option<&Schedule> {
        self.schedules.get(schedule)
    }

    fn schedule_override(&self, schedule: &ScheduleId) -> Option<ScheduleOverride> {
        self.schedule_overrides.get(schedule).cloned()
    }

    fn has_toggle(&self, toggle: &ToggleId) -> bool {
        self.toggles.contains_key(toggle)
    }

    fn toggle_on(&self, toggle: &ToggleId) -> bool {
        self.toggles.get(toggle).copied().unwrap_or(false)
    }

    fn queue(&self, queue: &QueueId) -> Option<&QueueSettings> {
        self.queues.get(queue)
    }

    fn queue_member_logged_in(&self, queue: &QueueId, extension: &ExtensionId) -> bool {
        self.queue_logins
            .contains(&(queue.clone(), extension.clone()))
    }

    fn queue_member_paused(&self, queue: &QueueId, extension: &ExtensionId) -> bool {
        self.queue_pauses
            .contains(&(queue.clone(), extension.clone()))
    }

    fn queue_answered_today(&self, queue: &QueueId, agent: &QueueAgent) -> u64 {
        self.queue_answered
            .get(&(queue.clone(), agent.clone()))
            .copied()
            .unwrap_or(0)
    }

    fn has_trunk(&self, trunk: &TrunkId) -> bool {
        self.trunks.contains(trunk)
    }

    fn trunk_carries_extensions(&self, trunk: &TrunkId) -> bool {
        self.trunks_carrying_extensions.contains(trunk)
    }

    fn whatsapp_number_places_calls(&self, number: &str) -> bool {
        self.whatsapp_calling.contains(number)
    }

    fn number_plan(&self) -> Option<&NumberPlan> {
        self.number_plan.as_ref()
    }

    fn owned_numbers(&self) -> Option<&OwnedNumbers> {
        self.owned_numbers.as_ref()
    }

    fn voice_bots(&self) -> &BTreeSet<VoiceBotId> {
        &self.voice_bots
    }

    fn bot_active_calls(&self, bot: &VoiceBotId) -> u32 {
        self.bot_active_calls.get(bot).copied().unwrap_or(0)
    }

    fn deployment_voice_bot(&self) -> Option<&VoiceBotId> {
        self.deployment_voice_bot.as_ref()
    }

    fn organisations_may_add_bots(&self) -> bool {
        !self.operator_bot_only
    }

    fn rings_teams(&self, extension: &ExtensionId) -> bool {
        self.teams_lines.contains(extension)
    }

    fn app_identity(&self, extension: &ExtensionId) -> Option<&str> {
        self.app_lines.get(extension).map(String::as_str)
    }

    fn extension_has_ims_line(&self, extension: &ExtensionId) -> bool {
        self.ims_lines.contains(extension)
    }

    fn has_transfer_destination(&self, name: &TransferDestinationName) -> bool {
        self.transfer_destinations.contains(name)
    }

    fn has_announcement_endpoint(&self, endpoint: &AnnouncementEndpointId) -> bool {
        self.announcement_endpoints.contains(endpoint)
    }

    fn extension_outbound_caller_id(&self, extension: &ExtensionId) -> Option<&str> {
        self.extension_outbound_caller_ids
            .get(extension)
            .map(String::as_str)
    }

    fn extension_do_not_disturb(&self, extension: &ExtensionId) -> bool {
        self.do_not_disturb.contains(extension)
    }

    fn extension_rejects_anonymous(&self, extension: &ExtensionId) -> bool {
        self.reject_anonymous.contains(extension)
    }

    fn extension_forwarding(&self, extension: &ExtensionId) -> Option<&Forwarding> {
        self.forwarding.get(extension)
    }

    fn forwarding_trunks(&self) -> &[TrunkId] {
        &self.forwarding_trunks
    }

    fn trunk_owns_number(&self, trunk: &TrunkId, number: &str) -> bool {
        self.trunk_numbers
            .get(trunk)
            .and_then(|numbers| numbers.owns(number))
            .unwrap_or(false)
    }

    fn flow(&self, flow: &FlowId) -> Option<FlowListing> {
        self.flows.get(flow).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_extension_bound_to_a_teams_user_rings_teams() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", false)
            .with_teams_line("202");
        assert!(directory.rings_teams(&ExtensionId::from("202")));
        // The control: an extension of the same organisation with no Teams user rings its phone.
        assert!(!directory.rings_teams(&ExtensionId::from("201")));
        assert!(!directory.rings_teams(&ExtensionId::from("299")));
    }

    #[test]
    fn only_an_extension_bound_to_an_app_rings_it_beside_its_phones() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_app_line("202", "alice.example.global");
        assert_eq!(
            directory.app_identity(&ExtensionId::from("202")),
            Some("alice.example.global")
        );
        // An app is rung beside the phones, never instead of them, so it says nothing about Teams.
        assert!(!directory.rings_teams(&ExtensionId::from("202")));
        // The control: an extension of the same organisation with no app has none.
        assert_eq!(directory.app_identity(&ExtensionId::from("201")), None);
        assert_eq!(directory.app_identity(&ExtensionId::from("299")), None);
    }

    #[test]
    fn only_an_extension_given_a_caller_id_has_one() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_extension_outbound_caller_id("201", "+15550123");
        assert_eq!(
            directory.extension_outbound_caller_id(&ExtensionId::from("201")),
            Some("+15550123")
        );
        // The control: an extension of the same organisation that was given none has none.
        assert_eq!(
            directory.extension_outbound_caller_id(&ExtensionId::from("202")),
            None
        );
    }

    #[test]
    fn do_not_disturb_reads_as_unavailable_and_only_for_the_extension_that_set_it() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_do_not_disturb("201");
        assert!(directory.extension_do_not_disturb(&ExtensionId::from("201")));
        assert_eq!(
            directory.extension_state(&ExtensionId::from("201")),
            ExtensionState::Unavailable
        );
        // The control: the neighbour is untouched and still takes a call.
        assert!(!directory.extension_do_not_disturb(&ExtensionId::from("202")));
        assert!(directory.extension_available(&ExtensionId::from("202")));
    }

    #[test]
    fn withholding_the_caller_id_is_read_only_for_the_extension_that_set_it() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_withhold_caller_id("201");
        assert!(directory.withholds_caller_id(&ExtensionId::from("201")));
        // The control: the neighbour presents, and the setting does not make the extension unavailable.
        assert!(!directory.withholds_caller_id(&ExtensionId::from("202")));
        assert!(directory.extension_available(&ExtensionId::from("201")));
    }

    #[test]
    fn forwarding_defaults_to_nothing_set_and_twenty_seconds() {
        let forwarding = Forwarding::default();
        assert!(!forwarding.is_set());
        assert_eq!(forwarding.no_answer_seconds, 20);
        let parsed: Forwarding =
            serde_json::from_str(r#"{"busy":{"to":"number","number":"+15550123"}}"#)
                .expect("parse");
        assert!(parsed.is_set());
        assert_eq!(parsed.no_answer_seconds, 20);
    }

    #[test]
    fn unknown_things_are_absent_and_off() {
        let directory = StaticDirectory::new();
        assert!(!directory.has_extension(&ExtensionId::from("201")));
        assert!(!directory.extension_available(&ExtensionId::from("201")));
        assert!(!directory.toggle_on(&ToggleId::from("night")));
        assert!(directory.schedule(&ScheduleId::from("office")).is_none());
    }

    #[test]
    fn extensions_carry_their_availability() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", false);
        assert!(directory.extension_available(&ExtensionId::from("201")));
        assert!(directory.has_extension(&ExtensionId::from("202")));
        assert!(!directory.extension_available(&ExtensionId::from("202")));
    }

    #[test]
    fn mailboxes_fall_back_to_the_default_message_length() {
        let directory = StaticDirectory::new()
            .with_mailbox("general", MailboxSettings::default())
            .with_mailbox(
                "sales",
                MailboxSettings {
                    greeting: Some(PromptId::from("sales-greeting")),
                    max_secs: Some(60),
                },
            );
        assert_eq!(
            directory.mailbox_max_secs(&MailboxId::from("general")),
            DEFAULT_VOICEMAIL_MAX_SECS
        );
        assert_eq!(directory.mailbox_max_secs(&MailboxId::from("sales")), 60);
        assert_eq!(
            directory.mailbox_greeting(&MailboxId::from("sales")),
            Some(PromptId::from("sales-greeting"))
        );
        assert_eq!(
            directory.mailbox_greeting(&MailboxId::from("general")),
            None
        );
    }

    #[test]
    fn an_extension_has_the_mailbox_of_its_own_and_nobody_elses() {
        let directory = StaticDirectory::new()
            .with_mailbox("vm-204", MailboxSettings::default())
            .with_extension("204", true)
            .with_extension("205", true)
            .with_extension_mailbox("204", "vm-204");
        assert_eq!(
            directory.extension_mailbox(&ExtensionId::from("204")),
            Some(MailboxId::from("vm-204"))
        );
        assert_eq!(directory.extension_mailbox(&ExtensionId::from("205")), None);
        assert_eq!(directory.extension_mailbox(&ExtensionId::from("999")), None);
    }

    #[test]
    fn prompts_know_their_duration() {
        let directory = StaticDirectory::new().with_prompt("menu", 6400);
        assert!(directory.has_prompt(&PromptId::from("menu")));
        assert_eq!(
            directory.prompt_duration_ms(&PromptId::from("menu")),
            Some(6400)
        );
        assert_eq!(directory.prompt_duration_ms(&PromptId::from("other")), None);
    }

    #[test]
    fn extension_states_are_three_valued_and_unknown_is_unavailable() {
        let directory = StaticDirectory::new()
            .with_extension_state("201", ExtensionState::Busy)
            .with_extension("202", true);
        assert_eq!(
            directory.extension_state(&ExtensionId::from("201")),
            ExtensionState::Busy
        );
        assert!(!directory.extension_available(&ExtensionId::from("201")));
        assert!(directory.extension_available(&ExtensionId::from("202")));
        assert_eq!(
            directory.extension_state(&ExtensionId::from("999")),
            ExtensionState::Unavailable
        );
    }

    #[test]
    fn queue_logins_are_per_queue() {
        let directory = StaticDirectory::new().with_queue_login("sales", "201");
        assert!(
            directory.queue_member_logged_in(&QueueId::from("sales"), &ExtensionId::from("201"))
        );
        assert!(
            !directory.queue_member_logged_in(&QueueId::from("support"), &ExtensionId::from("201"))
        );
        assert!(directory.queue(&QueueId::from("sales")).is_none());
    }

    #[test]
    fn toggles_report_their_position() {
        let directory = StaticDirectory::new()
            .with_toggle("night", true)
            .with_toggle("lunch", false);
        assert!(directory.toggle_on(&ToggleId::from("night")));
        assert!(directory.has_toggle(&ToggleId::from("lunch")));
        assert!(!directory.toggle_on(&ToggleId::from("lunch")));
    }

    #[test]
    fn a_block_naming_a_bot_gets_that_bot_and_never_another() {
        let directory = StaticDirectory::new()
            .with_voice_bot("assistant")
            .with_voice_bot("after-hours");
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("after-hours")), &directory),
            VoiceBotChoice::This(VoiceBotId::from("after-hours"))
        );
        // The bot named is gone: the call takes no bot rather than the other one, which is the whole
        // point of the arm. A block naming a bot never resolves to a bot it does not name.
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("retired")), &directory),
            VoiceBotChoice::Gone(VoiceBotId::from("retired"))
        );
    }

    #[test]
    fn a_block_naming_no_bot_takes_the_only_one_and_refuses_to_guess_between_two() {
        // A version published before a flow could name a bot. It keeps working while there is one bot,
        // and stops meaning anything the moment there are two.
        let none = StaticDirectory::new();
        assert_eq!(
            choose_voice_bot(None, &none),
            VoiceBotChoice::NothingConfigured
        );
        let one = StaticDirectory::new().with_voice_bot("assistant");
        assert_eq!(
            choose_voice_bot(None, &one),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
        let several = one.clone().with_voice_bot("after-hours");
        assert_eq!(
            choose_voice_bot(None, &several),
            VoiceBotChoice::Ambiguous(2)
        );
        // And the control that makes the refusal mean something: the same directory answers a block
        // that does name one, so "several bots" is not simply a directory nothing resolves against.
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("assistant")), &several),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
    }

    #[test]
    fn a_block_naming_no_bot_in_an_organisation_with_none_reaches_the_operators_bot() {
        let provided = StaticDirectory::new().with_deployment_voice_bot("operator-bot");
        assert_eq!(
            choose_voice_bot(None, &provided),
            VoiceBotChoice::ProvidedByOperator(VoiceBotId::from("operator-bot"))
        );
        // The control: the same directory without it resolves to nothing, as it always did.
        assert_eq!(
            choose_voice_bot(None, &StaticDirectory::new()),
            VoiceBotChoice::NothingConfigured
        );
        // The operator's bot is not one of the organisation's: nothing can name it.
        assert!(!provided.has_voice_bot(&VoiceBotId::from("operator-bot")));
    }

    #[test]
    fn with_organisation_bots_locked_every_block_resolves_to_the_operators_bot() {
        let open = StaticDirectory::new()
            .with_voice_bot("assistant")
            .with_voice_bot("after-hours")
            .with_deployment_voice_bot("operator-bot");
        let locked = open.clone().with_organisations_may_add_bots(false);
        let operator = VoiceBotChoice::ProvidedByOperator(VoiceBotId::from("operator-bot"));
        // Named, named and gone, and unnamed among several: all the operator's bot.
        for named in [Some("assistant"), Some("retired"), None] {
            let named = named.map(VoiceBotId::from);
            assert_eq!(
                choose_voice_bot(named.as_ref(), &locked),
                operator,
                "{named:?}"
            );
        }
        // The controls, on the same bots with the setting on: today's answers, none of them the operator's.
        assert!(open.organisations_may_add_bots(), "the default is on");
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("assistant")), &open),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("retired")), &open),
            VoiceBotChoice::Gone(VoiceBotId::from("retired"))
        );
        assert_eq!(choose_voice_bot(None, &open), VoiceBotChoice::Ambiguous(2));
        // Locked with no operator bot: nothing to reach, said as its own answer, never an organisation bot.
        let nothing = StaticDirectory::new()
            .with_voice_bot("assistant")
            .with_organisations_may_add_bots(false);
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("assistant")), &nothing),
            VoiceBotChoice::OperatorBotRequiredButNoneProvided
        );
    }

    #[test]
    fn the_organisations_own_bots_always_come_before_the_operators() {
        // One bot of its own: that one, as before the operator could provide one.
        let one = StaticDirectory::new()
            .with_deployment_voice_bot("operator-bot")
            .with_voice_bot("assistant");
        assert_eq!(
            choose_voice_bot(None, &one),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
        // Several: still ambiguous. The operator's bot is not a tie-breaker.
        let several = one.clone().with_voice_bot("after-hours");
        assert_eq!(
            choose_voice_bot(None, &several),
            VoiceBotChoice::Ambiguous(2)
        );
        // A block naming a bot that is gone never falls through to the operator's.
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("retired")), &one),
            VoiceBotChoice::Gone(VoiceBotId::from("retired"))
        );
        // Nor does naming the operator's bot outright reach it: it is not the organisation's to name.
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("operator-bot")), &one),
            VoiceBotChoice::Gone(VoiceBotId::from("operator-bot"))
        );
    }

    #[test]
    fn naming_the_operator_reaches_its_bot_whatever_bots_the_organisation_has() {
        let operator = VoiceBotId::from(crate::ids::OPERATOR_VOICE_BOT);
        let provided = VoiceBotChoice::ProvidedByOperator(VoiceBotId::from("operator-bot"));
        let base = StaticDirectory::new().with_deployment_voice_bot("operator-bot");
        let one = base.clone().with_voice_bot("assistant");
        let several = one.clone().with_voice_bot("after-hours");
        for (what, directory) in [("none", &base), ("one", &one), ("several", &several)] {
            assert_eq!(
                choose_voice_bot(Some(&operator), directory),
                provided,
                "{what}"
            );
        }
        // The controls on the same directories: naming one of the organisation's own still gets that one,
        // and naming none is still today's answer, so the reserved value did not move anything else.
        assert_eq!(
            choose_voice_bot(Some(&VoiceBotId::from("assistant")), &several),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
        assert_eq!(
            choose_voice_bot(None, &one),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
        assert_eq!(
            choose_voice_bot(None, &several),
            VoiceBotChoice::Ambiguous(2)
        );
        assert_eq!(choose_voice_bot(None, &base), provided);
        // With organisation bots locked it is the operator's bot too, and the same answer.
        assert_eq!(
            choose_voice_bot(
                Some(&operator),
                &several.clone().with_organisations_may_add_bots(false)
            ),
            provided
        );
    }

    #[test]
    fn naming_the_operator_where_it_provides_no_bot_is_its_own_answer() {
        let operator = VoiceBotId::from(crate::ids::OPERATOR_VOICE_BOT);
        let none = StaticDirectory::new().with_voice_bot("assistant");
        assert_eq!(
            choose_voice_bot(Some(&operator), &none),
            VoiceBotChoice::OperatorBotNamedButNoneProvided
        );
        // Never one of the organisation's bots in its place, locked or not.
        assert_eq!(
            choose_voice_bot(
                Some(&operator),
                &none.clone().with_organisations_may_add_bots(false)
            ),
            VoiceBotChoice::OperatorBotNamedButNoneProvided
        );
        // The control: naming none in the same directory takes the organisation's only bot.
        assert_eq!(
            choose_voice_bot(None, &none),
            VoiceBotChoice::This(VoiceBotId::from("assistant"))
        );
    }

    #[test]
    fn only_the_reserved_value_is_the_operator() {
        assert!(VoiceBotId::from("operator").is_operator());
        assert!(!VoiceBotId::from("Operator").is_operator());
        assert!(!VoiceBotId::from("operator-bot").is_operator());
        assert!(!VoiceBotId::from("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b").is_operator());
    }
}
