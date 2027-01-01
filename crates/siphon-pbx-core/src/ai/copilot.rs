//! Drafting a call flow from a description an administrator writes.
//!
//! **The validator is the grading function, and that is the whole design.** A model is asked for a flow
//! document, the answer is parsed and run through [`siphon_pbx_flow::validate::validate`] against the
//! organisation's own directory, and an answer with errors in it goes back to the model with those errors
//! quoted — a bounded number of times ([`ATTEMPTS`]). So the thing that decides whether a draft is any
//! good is not a prompt, a score or a second opinion: it is the one definition of a publishable flow that
//! the editor draws, the simulator runs and the executor obeys. A draft is never offered as though it
//! validated when it did not; what comes back carries its [`Validation`] and the console reads
//! [`Validation::is_publishable`] from it.
//!
//! **Nothing here publishes anything.** A draft is a draft: it is handed to the editor, and publishing
//! stays a human action through the existing route, with the existing validation and the existing
//! immutability. There is no path from this module to a `flows` write.
//!
//! **One model, one validator.** The document asked for is the same [`Flow`] the editor saves and the
//! executor runs, described to the model by the same [`FLOW_SCHEMA`] and the same
//! [`catalogue::CATALOGUE`] the MCP surface hands an external client. There is no copilot-specific
//! schema, no simplified intermediate form and no second validator — which is what keeps a draft from
//! being a document the rest of the product does not quite accept.
//!
//! # What leaves this machine
//!
//! More than any other capability, and it has to read that way. For a prompt, a sentence an administrator
//! typed goes out. Here, what goes out is that sentence **plus the organisation's own directory**: its
//! extension numbers and the names beside them, its trunk names, prompt names, voicemail boxes,
//! schedules, toggles and queues. That is configuration about a real business, and the sentence an
//! administrator reads before agreeing to it is
//! [`Capability::FlowCopilot::sends`](crate::ai::providers::Capability::sends) — in Rust, beside the code
//! that builds the request, for the reason every other disclosure in this tree is.
//!
//! [`Sharing`] is the narrower choice: [`Sharing::TheFlowLanguageOnly`] sends the brief and the flow
//! language and **no directory at all**, and the draft comes back naming placeholders an administrator
//! replaces in the editor. It is not free — the draft needs work — which is why it is a choice rather
//! than the default, and why the loop below stops asking the model to fix references it was never told.
//!
//! What never leaves, under either setting: a caller's audio, a recording, a transcript, a call detail
//! record. The copilot does not read calls, and [`Context`] is the whole of what it can see.
//!
//! **Air-gapped is normal.** No provider configured means no copilot: the console is told so plainly and
//! everything else works exactly as it did. Nothing here is on a call's path.

use std::fmt::Write as _;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use siphon_pbx_flow::catalogue::{self, CALL_VARIABLES};
use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::schema::FLOW_SCHEMA;
use siphon_pbx_flow::validate::{Issue, IssueCode, Severity, Validation, validate};

use crate::ai::providers::{Capability, ConfiguredModel, ProviderKind};
use crate::ai::refusal;
use crate::error::{Error, Result};
use crate::https::{self, HttpError, Limits, Request};

/// How many times one drafting asks the model: a first attempt and two repairs.
///
/// Bounded because each attempt is a paid request to somebody else's service on an administrator's
/// behalf, and because an answer still wrong on the third go is usually wrong about what was asked for
/// rather than about the schema — which is a thing to show the administrator, not to keep paying to
/// retry. Three is also what the repair is worth: the first repair fixes the ordinary slip (a port
/// misspelt, a block left unconnected), the second catches one it introduced while fixing the first, and
/// past that the answers in practice circle.
pub const ATTEMPTS: u8 = 3;

/// The most text a brief may carry. A description of a call flow is a paragraph or two; this is the
/// point at which somebody is pasting a document.
pub const MAX_BRIEF_CHARS: usize = 4_000;

/// How long one request to the model may take in total.
///
/// Longer than a speech generation's, because this is a model writing a few hundred lines of JSON rather
/// than reading a sentence aloud, and a whole drafting may take [`ATTEMPTS`] of these. The console says
/// what it is waiting for.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// The most one answer may be. A flow document with thirty blocks in it is tens of kilobytes; this
/// leaves generous room for the model's own notes beside it and still refuses an endpoint that answers
/// with something that is not an answer.
pub const MAX_ANSWER_BYTES: usize = 512 * 1024;

/// The output ceiling one dialect requires in the body. The other takes none, so this is not a shared
/// setting: it is a field of that dialect's request.
const ANTHROPIC_MAX_TOKENS: u32 = 16_384;

/// The dated version header that dialect requires. Its refusals are only JSON from this version
/// onwards, which is what makes a reason readable.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// How much of the organisation's directory the copilot is allowed to see, and therefore what leaves
/// this machine.
///
/// The two are not the same feature with a privacy switch on it: they produce different drafts. With the
/// directory, a draft names the extensions and prompts that exist and can be published as it stands.
/// Without it, a draft names placeholders and an administrator picks the real ones — so the narrower
/// disclosure is paid for in work rather than being free, and the console says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sharing {
    /// The brief and the organisation's directory. The default, and what makes a draft publishable.
    TheDirectory,
    /// The brief and the flow language, and nothing of the organisation. The draft names placeholders.
    TheFlowLanguageOnly,
}

impl Sharing {
    /// What a draft made under this setting sends off the machine, in the sentence the console prints.
    /// Both come from [`Capability::FlowCopilot`], so there is one definition of each and the console
    /// cannot print a third.
    pub fn sends(self) -> &'static str {
        match self {
            Self::TheDirectory => Capability::FlowCopilot.sends(),
            // The copilot is the one capability with a narrower form, so this cannot be `None` — but it
            // is answered rather than unwrapped, because a disclosure that panicked would be worse than
            // one that is merely the wider truth.
            Self::TheFlowLanguageOnly => Capability::FlowCopilot
                .sends_without_the_directory()
                .unwrap_or_else(|| Capability::FlowCopilot.sends()),
        }
    }

    /// Whether the model was told the organisation's directory, and so whether a reference into it is
    /// something the model could have got right.
    fn includes_the_directory(self) -> bool {
        self == Self::TheDirectory
    }
}

/// Why a drafting produced nothing. Every variant is safe to show an administrator, and none carries the
/// provider's key.
#[derive(Debug, thiserror::Error)]
pub enum CopilotError {
    /// The brief itself is not something to work from.
    #[error("{0}")]
    Brief(String),
    /// The endpoint could not be reached, or did not answer in time.
    #[error("{provider} could not be reached: {reason}")]
    Unreachable { provider: String, reason: String },
    /// The provider refused, and this is its own reason.
    #[error("{provider} refused to draft this flow ({status}): {reason}")]
    Refused {
        provider: String,
        status: u16,
        reason: String,
    },
    /// The answer was not in the shape this dialect answers in at all, so there was no text to read.
    #[error("{provider} answered in a shape this cannot read: {reason}")]
    NotAnAnswer { provider: String, reason: String },
    /// The model was asked [`ATTEMPTS`] times and never produced a flow document.
    #[error(
        "the copilot asked {asked} times and did not get a flow back. The last answer: {reason}"
    )]
    NeverADocument { asked: u8, reason: String },
    /// The model is stored but not usable as it stands. Settings are checked when they are saved, so
    /// this only happens to a row changed behind the console's back.
    #[error("the model \u{201c}{model}\u{201d} cannot draft a flow: {reason}")]
    NotConfigured { model: String, reason: String },
}

impl From<CopilotError> for Error {
    /// A drafting that fails is the request's outcome rather than a fault of the server: the brief, the
    /// provider's refusal and an endpoint that is not there are all things an administrator acts on.
    fn from(error: CopilotError) -> Self {
        Self::Invalid(error.to_string())
    }
}

/// The brief as it will be sent: trimmed, and something to work from.
pub fn checked_brief(brief: &str) -> std::result::Result<&str, CopilotError> {
    let trimmed = brief.trim();
    if trimmed.is_empty() {
        return Err(CopilotError::Brief(
            "there is nothing to draft from: describe what the calls should do".to_owned(),
        ));
    }
    let characters = trimmed.chars().count();
    if characters > MAX_BRIEF_CHARS {
        return Err(CopilotError::Brief(format!(
            "a description may be at most {MAX_BRIEF_CHARS} characters, and this is {characters}"
        )));
    }
    Ok(trimmed)
}

/// What the copilot may name, and therefore the whole of what leaves this machine about the
/// organisation.
///
/// **This type is the disclosure.** The sentence an administrator agrees to lists these fields, so a
/// field added here without the sentence changing would make that sentence false. Nothing on it came off
/// a call: there is no number anybody dialled, no recording, no transcript and no call record, because
/// the copilot writes configuration and has no business reading traffic.
///
/// Rendered from the same records the console and the MCP `list_directory` tool show, rather than from a
/// query of its own, so there is one answer to "what may a flow name".
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// Extension number, the name beside it, and whether it has a mailbox of its own.
    pub extensions: Vec<(String, String, bool)>,
    /// Prompt id and name. Not the audio, and not the words in it: a flow names a prompt by id.
    pub prompts: Vec<(String, String)>,
    /// Mailbox id, name, and the extension it belongs to where it is somebody's own.
    pub mailboxes: Vec<(String, String, Option<String>)>,
    /// Schedule id, name and its weekly rules in words, which is what makes "office hours" answerable.
    pub schedules: Vec<(String, String, Vec<String>)>,
    /// Toggle id and name.
    pub toggles: Vec<(String, String)>,
    /// Queue id and name.
    pub queues: Vec<(String, String)>,
    /// Trunk id and name.
    pub trunks: Vec<(String, String)>,
    /// Voice bot id and name. Never an endpoint: where a bot is reached is no part of writing a flow.
    pub voice_bots: Vec<(String, String)>,
    /// Announcement endpoint id and name. Never the address or the token: where an endpoint is asked,
    /// and how it is let in, is no part of writing a flow.
    pub announcement_endpoints: Vec<(String, String)>,
    /// Flow id, name and which way its calls go, so a draft can hand a call to one of them. Never a
    /// flow's blocks: only what a go-to-flow block needs to name one.
    pub flows: Vec<(String, String, String)>,
    /// The organisation's time zone, so a schedule reads the way an administrator means it.
    pub time_zone: String,
}

impl Context {
    /// The organisation's directory as the copilot may name it.
    ///
    /// Loaded even for [`Sharing::TheFlowLanguageOnly`]'s sake never being needed — the caller simply
    /// does not load it then. There is no flag here that could be read the wrong way round: a context
    /// that was not loaded cannot be sent.
    pub async fn load(
        database: &crate::db::Database,
        tenant: &crate::TenantId,
        now: jiff::Timestamp,
    ) -> Result<Self> {
        use crate::access::Viewer;

        let extensions = crate::extensions::list(database, tenant).await?;
        let prompts = crate::prompts::list(database, tenant).await?;
        // The organisation's own, as the console lists them: a copilot is drafting for the organisation
        // rather than for one person, exactly as the MCP tool's comment says of a token.
        let mailboxes =
            crate::mailboxes::list(database, &Viewer::Everything(tenant.clone())).await?;
        let schedules = crate::schedules::list(database, tenant, now).await?;
        let toggles = crate::toggles::list(database, tenant).await?;
        let queues = crate::queues::list(database, tenant).await?;
        let trunks = crate::trunks::list(database, tenant).await?;
        let voice_bots = crate::voice_bots::list(database, tenant).await?;
        let announcement_endpoints = crate::announcement_endpoints::list(database, tenant).await?;
        let flows = crate::flows::list(database, tenant).await?;
        let organisation = crate::organisation::get(database, tenant).await?;
        Ok(Self {
            extensions: extensions
                .into_iter()
                .map(|extension| {
                    (
                        extension.number.as_str().to_owned(),
                        extension.name,
                        extension.mailbox.is_some(),
                    )
                })
                .collect(),
            prompts: prompts
                .into_iter()
                .map(|prompt| (prompt.id.as_str().to_owned(), prompt.name))
                .collect(),
            mailboxes: mailboxes
                .into_iter()
                .map(|mailbox| {
                    (
                        mailbox.id.as_str().to_owned(),
                        mailbox.name,
                        mailbox
                            .extension
                            .map(|extension| extension.as_str().to_owned()),
                    )
                })
                .collect(),
            schedules: schedules
                .into_iter()
                .map(|schedule| {
                    (
                        schedule.id.as_str().to_owned(),
                        schedule.schedule.name,
                        schedule.summary,
                    )
                })
                .collect(),
            toggles: toggles
                .into_iter()
                .map(|toggle| (toggle.id.as_str().to_owned(), toggle.name))
                .collect(),
            queues: queues
                .into_iter()
                .map(|queue| (queue.id.as_str().to_owned(), queue.settings.name))
                .collect(),
            trunks: trunks
                .into_iter()
                .map(|trunk| (trunk.id.as_str().to_owned(), trunk.name))
                .collect(),
            voice_bots: voice_bots
                .into_iter()
                .map(|bot| (bot.id.as_str().to_owned(), bot.name))
                .collect(),
            announcement_endpoints: announcement_endpoints
                .into_iter()
                .map(|endpoint| (endpoint.id.as_str().to_owned(), endpoint.name))
                .collect(),
            flows: flows
                .into_iter()
                .map(|flow| {
                    (
                        flow.id.as_str().to_owned(),
                        flow.name,
                        flow.direction.as_str().to_owned(),
                    )
                })
                .collect(),
            time_zone: organisation.time_zone.as_str().to_owned(),
        })
    }

    /// The directory as the model reads it.
    fn as_prompt(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "# This organisation\n");
        let _ = writeln!(text, "Time zone: {}\n", self.time_zone);
        let section = |text: &mut String, heading: &str, lines: Vec<String>, empty: &str| {
            let _ = writeln!(text, "## {heading}");
            if lines.is_empty() {
                let _ = writeln!(text, "{empty}\n");
                return;
            }
            for line in lines {
                let _ = writeln!(text, "- {line}");
            }
            let _ = writeln!(text);
        };
        section(
            &mut text,
            "Extensions (a ring block names the number)",
            self.extensions
                .iter()
                .map(|(number, name, mailbox)| {
                    let own = if *mailbox {
                        "has a mailbox of its own"
                    } else {
                        "no mailbox of its own"
                    };
                    format!("{number} \u{2014} {name} ({own})")
                })
                .collect(),
            "There are none. Do not use a ring or extension-status block.",
        );
        section(
            &mut text,
            "Prompts (an announcement or menu names the id)",
            self.prompts
                .iter()
                .map(|(id, name)| format!("{id} \u{2014} {name}"))
                .collect(),
            "There are none, so do not use an announcement, a menu or hold music.",
        );
        section(
            &mut text,
            "Voicemail boxes",
            self.mailboxes
                .iter()
                .map(|(id, name, extension)| match extension {
                    Some(extension) => {
                        format!("{id} \u{2014} {name} (extension {extension}'s own)")
                    }
                    None => format!("{id} \u{2014} {name} (shared)"),
                })
                .collect(),
            "There are none, so do not use a voicemail block.",
        );
        section(
            &mut text,
            "Schedules",
            self.schedules
                .iter()
                .map(|(id, name, summary)| format!("{id} \u{2014} {name} ({})", summary.join("; ")))
                .collect(),
            "There are none, so do not use a time schedule block.",
        );
        section(
            &mut text,
            "Toggles",
            self.toggles
                .iter()
                .map(|(id, name)| format!("{id} \u{2014} {name}"))
                .collect(),
            "There are none, so do not use an override or set-override block.",
        );
        section(
            &mut text,
            "Queues",
            self.queues
                .iter()
                .map(|(id, name)| format!("{id} \u{2014} {name}"))
                .collect(),
            "There are none.",
        );
        section(
            &mut text,
            "Trunks (a dial out or a divert outside names the id)",
            self.trunks
                .iter()
                .map(|(id, name)| format!("{id} \u{2014} {name}"))
                .collect(),
            "There are none, so do not dial out or divert to a number outside.",
        );
        section(
            &mut text,
            "Voice bots",
            self.voice_bots
                .iter()
                .map(|(id, name)| format!("{id} \u{2014} {name}"))
                .collect(),
            "There are none, so do not use a voice bot, a prepare bot or a spoken menu.",
        );
        section(
            &mut text,
            "Announcement endpoints (a remote announcement block names the id)",
            self.announcement_endpoints
                .iter()
                .map(|(id, name)| format!("{id} \u{2014} {name}"))
                .collect(),
            "There are none, so do not use a remote announcement block.",
        );
        section(
            &mut text,
            "Flows (a go-to-flow block names the id, and only a flow that goes the same way as the one you are drafting)",
            self.flows
                .iter()
                .map(|(id, name, direction)| format!("{id} \u{2014} {name} ({direction})"))
                .collect(),
            "There are none, so do not use a go-to-flow block.",
        );
        text
    }
}

/// Who said a turn of the conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// This process, on the administrator's behalf: the brief, and each repair.
    Us,
    /// The model's own previous answer, quoted back so a repair is a correction rather than a restart.
    TheModel,
}

/// One turn.
#[derive(Debug, Clone)]
pub struct Turn {
    pub speaker: Speaker,
    pub text: String,
}

/// The whole of what one request sends: standing instructions, and the turns so far.
///
/// Kept as instructions plus turns rather than as a built body, because the two dialects carry standing
/// instructions differently — one as a first message, the other as a field of its own — and a body built
/// for one of them would have to be taken apart to make the other.
#[derive(Debug, Clone)]
pub struct Conversation {
    instructions: String,
    turns: Vec<Turn>,
}

impl Conversation {
    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }
}

/// A draft, with what the validator says about it.
///
/// `validation` travels with the flow and is never summarised into a boolean here: the console reads
/// [`Validation::is_publishable`], which is the same thing the publish route will read, so a draft
/// cannot be presented as ready by one and refused by the other.
#[derive(Debug, Clone)]
pub struct Draft {
    pub flow: Flow,
    pub validation: Validation,
    /// The model's own explanation of what it drew, for the administrator to read. Untrusted text:
    /// bounded, and never interpreted.
    pub notes: String,
    /// The call the model proposes to demonstrate the flow with, in the shape the simulate endpoint
    /// takes, with no flow of its own. The caller runs it through the real simulator; this module does
    /// not simulate anything.
    pub demonstration: Option<Value>,
    /// How many times the model was asked to get here, 1 through [`ATTEMPTS`].
    pub asked: u8,
}

/// What reading one answer settled.
#[derive(Debug)]
pub enum Progress {
    /// A draft the copilot is finished with: it validates, or everything still wrong with it is the
    /// administrator's to fill in because the model was never told the directory.
    Drafted(Draft),
    /// Ask again. [`Drafting::conversation`] now carries the answer and what was wrong with it.
    AskAgain {
        /// What is being asked to be put right, for the log and for the console's progress line.
        why: String,
    },
    /// Out of attempts, with the last draft if any answer parsed at all.
    GaveUp {
        why: String,
        last: Option<Box<Draft>>,
    },
}

/// One drafting: the conversation, how many times the model has been asked, and the grading.
#[derive(Debug)]
pub struct Drafting {
    conversation: Conversation,
    asked: u8,
    sharing: Sharing,
}

impl Drafting {
    /// Begin a drafting from `brief`. `context` is `None` for [`Sharing::TheFlowLanguageOnly`], which is
    /// what makes it impossible to send a directory under that setting: there is nothing to send.
    pub fn new(
        brief: &str,
        sharing: Sharing,
        context: Option<&Context>,
    ) -> std::result::Result<Self, CopilotError> {
        let brief = checked_brief(brief)?;
        // The one combination that would be a lie: claiming the narrower disclosure and sending the
        // directory anyway, or claiming the wider one and sending nothing. Refused rather than resolved,
        // because either way round the sentence the administrator agreed to would not be what happened.
        if sharing.includes_the_directory() != context.is_some() {
            return Err(CopilotError::Brief(
                "the copilot was asked to share one thing and given another; this is a bug, and the request is refused rather than sending something other than what was disclosed"
                    .to_owned(),
            ));
        }
        Ok(Self {
            conversation: Conversation {
                instructions: instructions(sharing, context),
                turns: vec![Turn {
                    speaker: Speaker::Us,
                    text: format!(
                        "Draft a call flow for this. Answer with the JSON object and nothing else.\n\n{brief}"
                    ),
                }],
            },
            asked: 0,
            sharing,
        })
    }

    /// What to send next.
    pub fn conversation(&self) -> &Conversation {
        &self.conversation
    }

    /// How many times the model has been asked so far.
    pub fn asked(&self) -> u8 {
        self.asked
    }

    /// Whether there is another attempt left after the one just read.
    fn may_ask_again(&self) -> bool {
        self.asked < ATTEMPTS
    }

    /// Read what the model answered, graded against `directory` by the one validator.
    ///
    /// `directory` is the organisation's real directory in both sharing modes. That is deliberate: under
    /// [`Sharing::TheFlowLanguageOnly`] the model was not *told* the directory, but the draft is still
    /// graded against it, so the administrator is shown exactly which placeholders they have to replace
    /// instead of being left to find out at publish time.
    pub fn read(&mut self, answer: &str, directory: &dyn Directory) -> Progress {
        self.asked = self.asked.saturating_add(1);
        self.conversation.turns.push(Turn {
            speaker: Speaker::TheModel,
            text: answer.to_owned(),
        });
        let answered = match parse(answer) {
            Ok(answered) => answered,
            Err(fault) => {
                let why = fault.to_string();
                if !self.may_ask_again() {
                    return Progress::GaveUp {
                        why: why.clone(),
                        last: None,
                    };
                }
                self.conversation.turns.push(Turn {
                    speaker: Speaker::Us,
                    text: fault.repair(),
                });
                return Progress::AskAgain { why };
            }
        };
        let validation = validate(&answered.flow, directory);
        let draft = Draft {
            flow: answered.flow,
            validation,
            notes: answered.notes,
            demonstration: answered.demonstration,
            asked: self.asked,
        };
        let outstanding = self.outstanding(&draft.validation);
        if outstanding.is_empty() {
            return Progress::Drafted(draft);
        }
        let why = format!(
            "{} thing{} the model has to put right",
            outstanding.len(),
            if outstanding.len() == 1 { "" } else { "s" }
        );
        if !self.may_ask_again() {
            return Progress::GaveUp {
                why,
                last: Some(Box::new(draft)),
            };
        }
        let repair = repair_for(&outstanding);
        self.conversation.turns.push(Turn {
            speaker: Speaker::Us,
            text: repair,
        });
        Progress::AskAgain { why }
    }

    /// The errors the model is being asked to put right.
    ///
    /// Warnings are not here, and that follows from the one definition rather than from a choice made
    /// twice: [`Validation::is_publishable`] allows warnings, so a warning is not a reason to spend an
    /// attempt. Under [`Sharing::TheFlowLanguageOnly`] a reference into the directory is not here either,
    /// because the model was deliberately not told the names and a placeholder is the expected answer —
    /// asking it to "fix" one would burn every attempt on the one thing it cannot know.
    fn outstanding<'a>(&self, validation: &'a Validation) -> Vec<&'a Issue> {
        validation
            .issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .filter(|issue| {
                self.sharing.includes_the_directory()
                    || !needs_the_organisations_own_data(issue.code)
            })
            .collect()
    }
}

/// Whether putting this issue right needs something only the organisation's own data can supply.
///
/// Two things turn on it, and the second is the subtle one:
///
///   * under [`Sharing::TheFlowLanguageOnly`] these are not the model's to fix, because it was
///     deliberately not told them. Spending attempts asking a model to invent an extension number
///     nobody gave it is how a bounded loop turns into three wasted requests and no draft;
///   * under [`Sharing::TheDirectory`] it makes no difference at all, because there every error is the
///     model's to fix. So this line is only ever read in the narrower mode.
///
/// Exhaustive on purpose: a new [`IssueCode`] does not compile until somebody has said which side it
/// falls on. Getting one wrong is not loud, which is why the match is written out in full rather than
/// ending in a wildcard.
fn needs_the_organisations_own_data(code: IssueCode) -> bool {
    match code {
        // A reference by id or number to something that has to already exist.
        IssueCode::UnknownExtension
        | IssueCode::UnknownPrompt
        | IssueCode::UnknownMailbox
        | IssueCode::UnknownSchedule
        | IssueCode::UnknownToggle
        | IssueCode::UnknownQueue
        | IssueCode::UnknownTrunk
        // Whether the organisation has a trunk that carries calls out is its own set-up.
        | IssueCode::NoOutboundTrunk
        | IssueCode::UnknownVoiceBot
        | IssueCode::UnknownAnnouncementEndpoint
        // Which other flows the organisation has, and which way each goes, is the organisation's own.
        | IssueCode::UnknownFlow
        | IssueCode::WrongFlowDirection
        | IssueCode::FlowNotLive
        // A transfer destination is the organisation's own list.
        | IssueCode::UnknownTransferDestination
        // The block names no bot and the organisation has several. Which one is a fact about the
        // organisation, so without the directory the model cannot choose.
        | IssueCode::AmbiguousVoiceBot
        // The operator lets organisations use only its own bot: the operator's setting, not the flow's.
        | IssueCode::VoiceBotReplacedByOperators
        // The organisation's own telephone numbers. A flow claims them, but which numbers it has to
        // choose from is not in the flow language, so a model that was not told them is told to claim
        // none and the administrator claims them in the editor.
        | IssueCode::NoNumbers
        | IssueCode::InvalidNumber
        // Which numbers are emergency numbers is partly the organisation's own plan.
        | IssueCode::EmergencyNumberClaimed
        | IssueCode::InvalidRange
        // Whether a block of numbers overlaps another flow's needs every other flow of the
        // organisation, which no amount of the flow language supplies.
        | IssueCode::OverlappingRanges
        // Which numbers the organisation owns is its own list, which the flow language does not carry.
        | IssueCode::NumberNotOwned
        // Which business numbers are bound to WhatsApp with a password is the organisation's own setup.
        | IssueCode::WhatsAppNumberCannotCall => true,
        // Everything else is the flow language: the model has the schema and the catalogue, so it could
        // have got these right from what it was given, whatever it was told about the organisation.
        //
        // `NoExtensions` and `NoTrunks` are on this side although they are about the directory's
        // subjects, because both mean "the list is empty" — and writing a placeholder into an empty
        // list is something the model can do from the instructions alone. The placeholder then fails as
        // an `Unknown*` above, which is the administrator's, so the two together land the call in the
        // right place.
        // The copilot drafts a flow that has no id yet, so it cannot name itself; the check that needs the id
        // is made where the flow has one.
        IssueCode::GoesToItself
        | IssueCode::NoEntry
        | IssueCode::MultipleEntries
        | IssueCode::EntryHasInput
        | IssueCode::DuplicateNodeId
        | IssueCode::EdgeFromUnknownNode
        | IssueCode::EdgeToUnknownNode
        | IssueCode::UnknownPort
        | IssueCode::PortConnectedTwice
        | IssueCode::UnconnectedPort
        | IssueCode::Unreachable
        | IssueCode::InstantCycle
        | IssueCode::InvalidVariableName
        | IssueCode::ReadOnlyVariable
        | IssueCode::DuplicatePort
        | IssueCode::InvalidDigits
        | IssueCode::AmbiguousDigits
        | IssueCode::NoExtensions
        | IssueCode::OutOfRange
        | IssueCode::MixedDirections
        | IssueCode::NoDiallingPlan
        | IssueCode::NoTrunks
        // Listing trunks beside "every outbound trunk" is the flow language: drop one of the two.
        | IssueCode::TrunksBesideEveryOutboundTrunk
        // The shape of a dial out to WhatsApp is the flow language too: the model has the schema for it.
        | IssueCode::WhatsAppBesideTrunks
        | IssueCode::InvalidWhatsAppNumber
        | IssueCode::WhatsAppSetting
        // Where the called number may be presented is the flow language: the model has the schema for it.
        | IssueCode::CalledNumberCallerId
        // Which number a dial out places, and the Prepare bot port that supplies it, are the graph's shape.
        | IssueCode::DialToAnotherVariable
        | IssueCode::NoPreparedNumber
        | IssueCode::NoRingingExtension
        | IssueCode::NoExtensionMailbox
        | IssueCode::NoInstructions
        | IssueCode::NoOptions
        | IssueCode::NoVoiceBot
        // A pool that is not one (a single bot beside it, one member, a repeat, a weight out of range) is the
        // shape of the block.
        | IssueCode::InvalidBotPool
        // "A bot cannot have the audio while a transcript's tee has it", which is fixed by moving the
        // voice block or the step that attached — the shape of the graph, not a name in the directory.
        | IssueCode::BotUnderATranscript
        // The same for the listener's: how a stream is laid out is the block's own setting, not a name in the
        // directory.
        | IssueCode::ListenStereoNeedsBothParties
        // The same for a translation, and the other two of the Translate step's checks are shape too.
        | IssueCode::BotUnderATranslation
        | IssueCode::TranslatesNothing
        | IssueCode::SameTranslationLanguage
        // The caller's place in a queue's line not being read out is a fact about this release's prompt
        // library, not about the organisation's data: it is the queue's own setting either way.
        | IssueCode::QueuePositionIsNotSpoken
        // A name written twice is the flow language: removing the second needs nothing the model lacks.
        | IssueCode::DuplicateTransferDestination
        // Removing a cable is the flow language too.
        | IssueCode::TransferredPortConnected
        // Writing a number with its + is the flow language too.
        | IssueCode::CallerNumberWithoutPlus => false,
    }
}

/// The repair turn for a set of errors: the validator's own messages, which is what makes this a
/// correction rather than a second opinion.
fn repair_for(issues: &[&Issue]) -> String {
    let mut text = String::from(
        "That document does not validate. The checker found these errors. Fix every one and answer with the whole corrected JSON object again \u{2014} not a patch, and not an explanation on its own.\n",
    );
    for issue in issues {
        let where_at = match (&issue.node, &issue.port) {
            (Some(node), Some(port)) => format!(
                " [node {node}, port {port}]",
                node = node.as_str(),
                port = port.as_str()
            ),
            (Some(node), None) => format!(" [node {node}]", node = node.as_str()),
            (None, _) => String::new(),
        };
        let _ = writeln!(
            text,
            "- {}{where_at}: {}",
            code_name(issue.code),
            issue.message
        );
    }
    text
}

/// The code as the editor and the API spell it, so the model sees the same word a person would.
fn code_name(code: IssueCode) -> String {
    serde_json::to_value(code)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "error".to_owned())
}

/// Why an answer was not a flow document.
#[derive(Debug, thiserror::Error)]
enum ParseFault {
    #[error("it is not JSON: {0}")]
    NotJson(String),
    #[error("it has no \"flow\" in it")]
    NoFlow,
    #[error("its \"flow\" is not a flow document: {0}")]
    NotAFlow(String),
    #[error("its \"demonstration\" names a flow of its own")]
    DemonstrationNamesAFlow,
}

impl ParseFault {
    /// What to send back so the next attempt is about this.
    fn repair(&self) -> String {
        let what = match self {
            Self::NotJson(_) => {
                "Answer with one JSON object and nothing else: no prose before or after it, and no code fence."
            }
            Self::NoFlow => "The object needs a \"flow\" whose value is the flow document.",
            Self::NotAFlow(_) => {
                "The \"flow\" has to match the schema exactly. Every block's settings are listed there, unknown fields are refused, and a port has to be one the block actually has."
            }
            Self::DemonstrationNamesAFlow => {
                "The \"demonstration\" describes the call only. Leave \"flow\" out of it: the flow it runs on is the one you drafted."
            }
        };
        format!("That answer could not be read: {self}. {what}")
    }
}

/// A model's answer, read.
#[derive(Debug)]
struct Answered {
    flow: Flow,
    notes: String,
    demonstration: Option<Value>,
}

/// The longest explanation kept from an answer. It is shown to an administrator, so it is bounded: a
/// model is not given the console's page to write.
const MAX_NOTES_CHARS: usize = 2_000;

/// Read an answer into a flow, the model's notes and the call it proposes.
///
/// Lenient about an extra field *beside* the flow, strict about everything *inside* it. The line is
/// deliberate: an unexpected key at the top level cannot configure anything, while an unexpected key
/// inside a block would be a setting the author believed they were setting — which is exactly why [`Flow`]
/// denies unknown fields, and that strictness is kept rather than worked around here.
fn parse(answer: &str) -> std::result::Result<Answered, ParseFault> {
    let text = unfenced(answer);
    let value: Value =
        serde_json::from_str(text).map_err(|error| ParseFault::NotJson(error.to_string()))?;
    let document = value.get("flow").ok_or(ParseFault::NoFlow)?;
    let flow: Flow = serde_json::from_value(document.clone())
        .map_err(|error| ParseFault::NotAFlow(error.to_string()))?;
    let demonstration = match value.get("demonstration") {
        None | Some(Value::Null) => None,
        Some(Value::Object(fields)) => {
            if fields.contains_key("flow") {
                return Err(ParseFault::DemonstrationNamesAFlow);
            }
            Some(Value::Object(fields.clone()))
        }
        // Not worth an attempt: the draft is the point and a demonstration in no shape at all is
        // simply dropped, which the caller reports as "no demonstration" rather than as a failure.
        Some(_) => None,
    };
    let notes = value
        .get("notes")
        .and_then(Value::as_str)
        .map(|notes| notes.trim().chars().take(MAX_NOTES_CHARS).collect())
        .unwrap_or_default();
    Ok(Answered {
        flow,
        notes,
        demonstration,
    })
}

/// The answer with a code fence taken off, if it came in one.
///
/// Models put JSON in a fence however plainly they are asked not to, and refusing one would spend an
/// attempt on punctuation. Anything else about the answer is left exactly as it arrived, so a fence is
/// the only shape forgiven here.
fn unfenced(answer: &str) -> &str {
    let trimmed = answer.trim();
    let Some(after) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    // ```json\n{...}\n``` and ```\n{...}\n``` both arrive; the word after the ticks, if any, runs to
    // the end of that line.
    let body = after.split_once('\n').map_or(after, |(_, rest)| rest);
    body.trim().strip_suffix("```").unwrap_or(body).trim()
}

/// The standing instructions: what the flow language is, what to answer with, and what this
/// organisation has.
fn instructions(sharing: Sharing, context: Option<&Context>) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "You draft call flows for a telephone system. A call flow is a graph: blocks with typed output \
         ports, and edges joining one block's port to the next block. You answer with one JSON object \
         and nothing else.\n"
    );
    let _ = writeln!(
        text,
        "The object has:\n\
         - \"flow\": the flow document, matching the JSON Schema below exactly.\n\
         - \"notes\": two or three sentences for the administrator about what you drew and anything you \
         had to assume. Plain text.\n\
         - \"demonstration\": one call to show the flow working, as the fields below describe. Choose \
         the call the description is really about, so the administrator sees the path they asked for. \
         Do not put a \"flow\" inside it.\n"
    );
    let _ = writeln!(
        text,
        "Rules that a document is checked against, so getting them wrong costs a round trip:\n\
         - Exactly one entry block, and nothing may connect into it.\n\
         - Every output port a block has must be connected, and a port carries at most one edge. The \
         ports of each block are in the catalogue below; a block with no ports ends the call.\n\
         - Every block must be reachable from the entry block.\n\
         - An inbound flow starts at an \"inbound\" block and must claim at least one number; an \
         outbound flow starts at an \"outbound\" block. Never both in one flow.\n\
         - A ring, a divert, a queue and a dial out end the flow when the call is answered, so their \
         ports are the ways they do *not* connect: no answer, busy, unavailable.\n\
         - Do not use a \"queue\" block: a queue runs in the simulator but cannot be published in this \
         release. Use a ring group instead.\n"
    );
    let _ = writeln!(
        text,
        "# The demonstration\n\n\
         \"local_time\" (required, such as 2026-09-16T10:00:00, on the organisation's own wall clock), \
         \"caller_number\" (required), and optionally \"caller_name\", \"dialled_number\", \"keys\" \
         (each {{\"at_ms\": N, \"key\": \"1\"}}), \"phones\" (by extension number, each {{\"state\": \
         \"available\" | \"busy\" | \"unavailable\", \"answer_after_ms\": N}}; an extension you do not \
         list cannot be reached), \"caller_hangs_up_at_ms\", \"time_zone\".\n"
    );
    let _ = writeln!(
        text,
        "# The block catalogue\n\n```json\n{}\n```\n",
        serde_json::to_string_pretty(&catalogue::CATALOGUE).unwrap_or_else(|_| "[]".to_owned())
    );
    let _ = writeln!(
        text,
        "# The call's own variables\n\n```json\n{}\n```\n",
        serde_json::to_string_pretty(&CALL_VARIABLES).unwrap_or_else(|_| "[]".to_owned())
    );
    let _ = writeln!(
        text,
        "# The flow document schema\n\n```json\n{FLOW_SCHEMA}\n```\n"
    );
    match (sharing, context) {
        (Sharing::TheDirectory, Some(context)) => {
            let _ = writeln!(text, "{}", context.as_prompt());
        }
        _ => {
            let _ = writeln!(
                text,
                "# This organisation\n\n\
                 You have NOT been told this organisation's extensions, prompts, voicemail boxes, \
                 schedules, toggles, queues, trunks, voice bots, announcement endpoints or other flows, and you must not guess at them. \
                 Where a block needs one, write a placeholder beginning \"REPLACE-ME-\" that says what \
                 it is for: \"REPLACE-ME-the-extension-for-reception\", \
                 \"REPLACE-ME-the-greeting-to-play\", \"REPLACE-ME-the-office-hours-schedule\". The \
                 administrator will pick the real ones in the editor, and the checker will list every \
                 placeholder for them.\n\n\
                 You have also NOT been told which telephone numbers this organisation has, so leave \
                 the inbound block's \"numbers\" an empty list and \"catch_all\" false. Do not invent a \
                 number and do not claim every other number. Draw the structure correctly; that is what \
                 you are being asked for.\n"
            );
        }
    }
    text
}

/// The whole URL a drafting with this model sends to.
///
/// None where the model's provider does not draft flows at all, which a model cannot be created on and so
/// only happens to a row changed behind the console's back.
pub fn endpoint_url(model: &ConfiguredModel) -> Option<String> {
    model
        .kind
        .path_for(Capability::FlowCopilot)
        .map(|path| format!("{}{path}", model.base_url))
}

/// The one request this model's provider takes to answer `conversation`.
///
/// Each shape is the provider's own. The two differ in ways worth keeping in one place: one carries the
/// standing instructions as a first message with a role of its own while the other has a top-level field
/// for them, one requires an output ceiling in the body and the other takes none, and the credential goes
/// in a different header under a different scheme. Nothing here is inferred from the other.
fn request(
    model: &ConfiguredModel,
    conversation: &Conversation,
) -> std::result::Result<Request, HttpError> {
    let url = endpoint_url(model).ok_or_else(|| {
        HttpError::Url(format!(
            "{} does not draft call flows, so there is no address to send this to",
            model.provider_name
        ))
    })?;
    let turns: Vec<Value> = conversation
        .turns
        .iter()
        .map(|turn| {
            serde_json::json!({
                "role": match turn.speaker {
                    Speaker::Us => "user",
                    Speaker::TheModel => "assistant",
                },
                "content": turn.text,
            })
        })
        .collect();
    let body = match model.kind {
        // Standing instructions as a first message with a role of its own, everything in one list.
        // Deliberately no `response_format`: the hosted service that defined this shape takes one, and
        // a self-hosted server implementing the same route may refuse the field outright — which would
        // read as a wrong key rather than as an unsupported option. The instructions ask for one JSON
        // object and `unfenced` forgives a fence, which covers it portably.
        ProviderKind::OpenAiCompatible => {
            let mut messages = vec![serde_json::json!({
                "role": "system",
                "content": conversation.instructions,
            })];
            messages.extend(turns);
            serde_json::json!({
                "model": model.model,
                "messages": messages,
                // The same brief twice should draft the same flow: this is configuration, not prose.
                "temperature": 0,
            })
        }
        // Standing instructions in a field of their own, and an output ceiling the route requires.
        ProviderKind::Anthropic => serde_json::json!({
            "model": model.model,
            "max_tokens": ANTHROPIC_MAX_TOKENS,
            "system": conversation.instructions,
            "messages": turns,
            "temperature": 0,
        }),
        // Neither speech kind holds a conversation, so `endpoint_url` returned none above and this arm
        // is unreachable. Written out rather than folded into a wildcard so that a kind which gains a
        // chat route is a compile error here, where its body shape has to be written.
        ProviderKind::Cartesia | ProviderKind::Deepgram => {
            return Err(HttpError::Url(format!(
                "{} does not draft call flows",
                model.provider_name
            )));
        }
    };
    let body = serde_json::to_vec(&body).map_err(|error| {
        // Built here from checked fields, so this cannot happen; saying so beats sending something
        // partial.
        HttpError::Url(format!("the request body could not be built: {error}"))
    })?;
    let mut request = Request::post(&url, "application/json", body)?;
    if model.kind == ProviderKind::Anthropic {
        request = request.header("anthropic-version", ANTHROPIC_VERSION)?;
    }
    if let Some(key) = &model.api_key {
        request = match model.kind {
            // The bare key in a header of its own rather than an `Authorization` scheme.
            ProviderKind::Anthropic => request.secret_header("x-api-key", key.as_str())?,
            _ => request.secret_header("authorization", &format!("Bearer {}", key.as_str()))?,
        };
    }
    Ok(request)
}

/// The model's text out of an answer in this dialect's shape.
///
/// Both put the text somewhere different, and one wraps it in a list of blocks of which only some are
/// text — so a block of another kind is skipped rather than being read as an empty answer.
fn answered_text(kind: ProviderKind, body: &[u8]) -> std::result::Result<String, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| format!("the answer is not JSON: {error}"))?;
    match kind {
        ProviderKind::OpenAiCompatible => value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| "it holds no choices[0].message.content".to_owned()),
        ProviderKind::Anthropic => {
            let blocks = value
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| "it holds no content blocks".to_owned())?;
            let text: String = blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect();
            if text.trim().is_empty() {
                return Err("none of its content blocks hold text".to_owned());
            }
            Ok(text)
        }
        ProviderKind::Cartesia | ProviderKind::Deepgram => {
            Err("this provider does not answer questions".to_owned())
        }
    }
}

/// Ask `model` what `conversation` asks, and return what it said.
///
/// One request on one connection with one deadline, exactly as a speech generation is. A non-2xx comes
/// back as the provider's own reason, which is the thing an administrator can act on.
pub async fn ask(
    model: &ConfiguredModel,
    conversation: &Conversation,
) -> std::result::Result<String, CopilotError> {
    let provider = model.provider_name.clone();
    let unreachable = |reason: String| CopilotError::Unreachable {
        provider: provider.clone(),
        reason,
    };
    // A stored row whose kind no longer serves its capability. Said as what it is rather than sent
    // somewhere there is no route, and rather than reported as an endpoint that could not be reached.
    if model.kind.path_for(Capability::FlowCopilot).is_none() {
        return Err(CopilotError::NotConfigured {
            model: model.model_name.clone(),
            reason: "its provider does not answer questions at all".to_owned(),
        });
    }
    if model.capability != Capability::FlowCopilot {
        return Err(CopilotError::NotConfigured {
            model: model.model_name.clone(),
            reason: format!(
                "it is set up for {}, and what a model may be asked is what an administrator agreed to send it",
                model.capability.as_str()
            ),
        });
    }
    let request = request(model, conversation).map_err(|error| unreachable(error.to_string()))?;
    let response = https::send(
        request,
        Limits {
            deadline: DEADLINE,
            max_response_bytes: MAX_ANSWER_BYTES,
        },
    )
    .await
    .map_err(|error| unreachable(error.to_string()))?;
    if !response.is_success() {
        return Err(CopilotError::Refused {
            provider,
            status: response.status,
            reason: refusal::reason(model.kind, &response.body, model.api_key.as_ref()),
        });
    }
    answered_text(model.kind, &response.body)
        .map_err(|reason| CopilotError::NotAnAnswer { provider, reason })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::providers::ApiKey;
    use siphon_pbx_flow::directory::{MailboxSettings, StaticDirectory};

    const KEY: &str = "sk-copilot-secret-do-not-print-me";

    /// Answers captured once from a real model, in `fixtures/`. See that directory's README for what
    /// each one is and where it came from.
    fn fixture(name: &str) -> String {
        let path = format!("{}/fixtures/copilot/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
    }

    /// The organisation the fixtures were drafted for: three extensions, two prompts, a shared mailbox
    /// and a schedule. Small on purpose — every name a fixture uses is here, so a fixture naming
    /// anything else is a fixture that does not match its own brief.
    fn directory() -> StaticDirectory {
        StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_extension("203", true)
            .with_mailbox("vm-201", MailboxSettings::default())
            .with_extension_mailbox("201", "vm-201")
            .with_mailbox("vm-general", MailboxSettings::default())
            .with_prompt("prompt-greeting", 4_200)
            .with_prompt("prompt-closed", 3_100)
            .with_schedule("schedule-office", office_hours())
    }

    fn office_hours() -> siphon_pbx_flow::schedule::Schedule {
        use siphon_pbx_flow::schedule::{Schedule, ZoneName};
        Schedule {
            name: "Office hours".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
            weekly: Vec::new(),
            holidays: Vec::new(),
        }
    }

    fn context() -> Context {
        Context {
            extensions: vec![
                ("201".to_owned(), "Reception".to_owned(), true),
                ("202".to_owned(), "Sales".to_owned(), true),
                ("203".to_owned(), "Support".to_owned(), true),
            ],
            prompts: vec![
                ("prompt-greeting".to_owned(), "Welcome".to_owned()),
                ("prompt-closed".to_owned(), "Closed".to_owned()),
            ],
            mailboxes: vec![("vm-general".to_owned(), "General".to_owned(), None)],
            schedules: vec![(
                "schedule-office".to_owned(),
                "Office hours".to_owned(),
                vec!["Mon\u{2013}Fri 09:00\u{2013}17:30".to_owned()],
            )],
            toggles: Vec::new(),
            queues: Vec::new(),
            trunks: vec![("trunk-carrier".to_owned(), "Carrier".to_owned())],
            voice_bots: Vec::new(),
            announcement_endpoints: vec![(
                "endpoint-weather".to_owned(),
                "Weather report".to_owned(),
            )],
            flows: vec![(
                "flow-dutch".to_owned(),
                "Dutch line".to_owned(),
                "inbound".to_owned(),
            )],
            time_zone: "Europe/Amsterdam".to_owned(),
        }
    }

    fn drafting() -> Drafting {
        Drafting::new(
            "Calls to the main number should hear the welcome greeting, then ring reception, and go to \
             the general mailbox if nobody answers. Outside office hours play the closed message and \
             take a message.",
            Sharing::TheDirectory,
            Some(&context()),
        )
        .expect("a drafting")
    }

    fn model(kind: ProviderKind, base_url: &str, key: Option<&str>) -> ConfiguredModel {
        ConfiguredModel {
            kind,
            capability: Capability::FlowCopilot,
            base_url: base_url.to_owned(),
            api_key: key.map(ApiKey::new),
            model: "a-drafting-model".to_owned(),
            language: None,
            provider_name: "Drafting".to_owned(),
            model_name: "Copilot".to_owned(),
        }
    }

    #[test]
    fn a_valid_answer_is_drafted_on_the_first_attempt() {
        let mut drafting = drafting();
        match drafting.read(&fixture("valid.json"), &directory()) {
            Progress::Drafted(draft) => {
                assert_eq!(draft.asked, 1);
                assert!(
                    draft.validation.is_publishable(),
                    "{:?}",
                    draft.validation.issues
                );
                assert!(!draft.flow.nodes.is_empty());
                assert!(!draft.notes.is_empty(), "the notes are shown to a person");
                assert!(
                    draft.demonstration.is_some(),
                    "the draft carries the call it proposes to show"
                );
            }
            other => panic!("expected a draft, got {other:?}"),
        }
        assert_eq!(drafting.asked(), 1);
    }

    #[test]
    fn an_answer_that_is_not_json_is_sent_back_with_what_to_do_about_it() {
        let mut drafting = drafting();
        let progress = drafting.read(&fixture("not_json.txt"), &directory());
        match &progress {
            Progress::AskAgain { why } => assert!(why.contains("not JSON"), "{why}"),
            other => panic!("expected another attempt, got {other:?}"),
        }
        // The repair quotes the fault and says what to answer with, and the model's own answer is in the
        // conversation so the next attempt is a correction rather than a restart.
        let turns = drafting.conversation().turns();
        assert_eq!(turns.len(), 3);
        assert_eq!(turns[1].speaker, Speaker::TheModel);
        assert_eq!(turns[2].speaker, Speaker::Us);
        assert!(
            turns[2].text.contains("one JSON object"),
            "{}",
            turns[2].text
        );
    }

    #[test]
    fn a_valid_json_answer_that_is_not_a_valid_flow_engages_the_repair_loop() {
        // The fixture is JSON a model really produced, and the flow in it parses: what is wrong with it
        // is a thing only the validator knows — a port left unconnected and a prompt that does not
        // exist. So this is the case the whole design turns on.
        let mut drafting = drafting();
        let progress = drafting.read(&fixture("invalid_flow.json"), &directory());
        match &progress {
            Progress::AskAgain { why } => assert!(why.contains("put right"), "{why}"),
            other => panic!("expected another attempt, got {other:?}"),
        }
        let repair = &drafting.conversation().turns()[2].text;
        // The validator's own codes and messages, not a paraphrase.
        assert!(repair.contains("unconnected_port"), "{repair}");
        assert!(repair.contains("unknown_prompt"), "{repair}");
        assert!(
            repair.contains("the whole corrected JSON object"),
            "{repair}"
        );

        // And the second answer settles it, which is the loop working end to end.
        match drafting.read(&fixture("repaired.json"), &directory()) {
            Progress::Drafted(draft) => {
                assert_eq!(draft.asked, 2);
                assert!(
                    draft.validation.is_publishable(),
                    "{:?}",
                    draft.validation.issues
                );
            }
            other => panic!("expected a draft, got {other:?}"),
        }
    }

    #[test]
    fn the_copilot_gives_up_after_the_attempt_bound_and_hands_back_what_it_had() {
        let mut drafting = drafting();
        for attempt in 1..ATTEMPTS {
            match drafting.read(&fixture("invalid_flow.json"), &directory()) {
                Progress::AskAgain { .. } => {}
                other => panic!("attempt {attempt} should ask again, got {other:?}"),
            }
        }
        // The last attempt does not ask again, whatever is still wrong.
        match drafting.read(&fixture("invalid_flow.json"), &directory()) {
            Progress::GaveUp { why, last } => {
                assert!(why.contains("put right"), "{why}");
                let draft = last.expect("the last draft is handed back, not thrown away");
                assert_eq!(draft.asked, ATTEMPTS);
                // Handed back WITH its errors. Never as though it validated.
                assert!(!draft.validation.is_publishable());
            }
            other => panic!("expected it to give up, got {other:?}"),
        }
        assert_eq!(drafting.asked(), ATTEMPTS);
    }

    #[test]
    fn nothing_is_asked_a_fourth_time_even_when_no_answer_ever_parsed() {
        let mut drafting = drafting();
        for _ in 1..ATTEMPTS {
            assert!(matches!(
                drafting.read("not an answer", &directory()),
                Progress::AskAgain { .. }
            ));
        }
        match drafting.read("not an answer", &directory()) {
            Progress::GaveUp { last, .. } => {
                assert!(
                    last.is_none(),
                    "no answer ever parsed, so there is no draft"
                )
            }
            other => panic!("expected it to give up, got {other:?}"),
        }
    }

    #[test]
    fn a_fence_round_the_json_is_forgiven_and_nothing_else_is() {
        assert_eq!(unfenced("  {\"a\":1}  "), "{\"a\":1}");
        assert_eq!(unfenced("```json\n{\"a\":1}\n```"), "{\"a\":1}");
        assert_eq!(unfenced("```\n{\"a\":1}\n```"), "{\"a\":1}");
        // Prose around it is not forgiven: that is a model ignoring the instructions, and the repair
        // says so rather than this guessing where the document starts.
        assert_eq!(unfenced("Here you go: {\"a\":1}"), "Here you go: {\"a\":1}");
        assert!(parse("Here you go: {\"flow\":{}}").is_err());
    }

    #[test]
    fn an_extra_field_beside_the_flow_is_ignored_and_one_inside_it_is_refused() {
        // Beside: harmless, and refusing it would spend an attempt on nothing.
        let beside = parse(
            r#"{"flow":{"name":"X","nodes":[],"edges":[]},"confidence":"high","notes":"ok"}"#,
        )
        .expect("an extra field beside the flow is ignored");
        assert_eq!(beside.notes, "ok");
        // Inside: refused, because a field nobody reads is a setting the author thought they set.
        let inside = parse(
            r#"{"flow":{"name":"X","nodes":[{"id":"a","block":{"type":"hang_up"},"colour":"red"}],"edges":[]}}"#,
        )
        .expect_err("an unknown field inside the flow is refused");
        assert!(matches!(inside, ParseFault::NotAFlow(_)), "{inside:?}");
    }

    #[test]
    fn a_demonstration_may_not_name_a_flow_of_its_own() {
        // Left unchecked this is the worst kind of wrong: the simulation would run and look healthy
        // while demonstrating a flow nobody is about to publish.
        let fault = parse(
            r#"{"flow":{"name":"X","nodes":[],"edges":[]},"demonstration":{"flow":{"name":"Y","nodes":[],"edges":[]},"caller_number":"+15550142"}}"#,
        )
        .expect_err("a demonstration naming its own flow is refused");
        assert!(
            matches!(fault, ParseFault::DemonstrationNamesAFlow),
            "{fault:?}"
        );
        assert!(fault.repair().contains("Leave \"flow\" out of it"));
    }

    #[test]
    fn a_brief_has_to_be_something_to_work_from() {
        assert!(checked_brief("   ").is_err());
        assert!(checked_brief(&"x".repeat(MAX_BRIEF_CHARS + 1)).is_err());
        assert_eq!(
            checked_brief("  ring reception  ").expect("a brief"),
            "ring reception"
        );
    }

    #[test]
    fn the_directory_goes_out_only_when_sharing_it_was_what_was_disclosed() {
        // The positive control first: both agreeing is what works.
        assert!(Drafting::new("x", Sharing::TheDirectory, Some(&context())).is_ok());
        assert!(Drafting::new("x", Sharing::TheFlowLanguageOnly, None).is_ok());
        // And each way of disagreeing is refused rather than resolved, because either way round what
        // was sent would not be what the administrator agreed to.
        assert!(Drafting::new("x", Sharing::TheDirectory, None).is_err());
        assert!(
            Drafting::new("x", Sharing::TheFlowLanguageOnly, Some(&context())).is_err(),
            "sending the directory under the narrower disclosure must be refused"
        );
    }

    #[test]
    fn nothing_of_the_organisation_is_in_the_prompt_when_the_directory_is_not_shared() {
        let narrow = Drafting::new("Ring reception.", Sharing::TheFlowLanguageOnly, None)
            .expect("a drafting");
        let sent = narrow.conversation().instructions();
        let context = context();
        let wide = Drafting::new("Ring reception.", Sharing::TheDirectory, Some(&context))
            .expect("a drafting");
        let shared = wide.conversation().instructions();

        // The exact check, and the one that cannot be fooled: the rendered directory block either went
        // or it did not. Driven off `as_prompt` itself, so a field added to `Context` is covered here
        // without anybody remembering to add it to a list.
        let block = context.as_prompt();
        assert!(
            !sent.contains(&block),
            "the directory block reached the prompt under the narrower disclosure"
        );
        // The positive control, in the same test: the wider setting really does send it, so the
        // assertion above is about the setting and not about an empty block.
        assert!(
            shared.contains(&block),
            "the wider disclosure has to actually send the directory, or the refusal above proves nothing"
        );

        // And each distinctive name individually, which catches a directory rendered some other way.
        //
        // Names only, not the numbers: `contains("202")` fails on this very prompt, because the
        // example timestamp in the instructions is `2026-09-16T10:00:00` and "2026" holds "202". A
        // three-digit extension is too short to be a substring test, so the numbers are checked in the
        // form the renderer actually writes them instead.
        for name in [
            "Reception",
            "prompt-greeting",
            "vm-general",
            "schedule-office",
            "trunk-carrier",
            "endpoint-weather",
            "Weather report",
            "Europe/Amsterdam",
        ] {
            assert!(
                !sent.contains(name),
                "{name:?} reached the prompt under the narrower disclosure"
            );
            assert!(shared.contains(name), "{name:?} is part of the wider one");
        }
        for (number, name, _) in &context.extensions {
            let line = format!("- {number} \u{2014} {name}");
            assert!(!sent.contains(&line), "{line:?} reached the narrow prompt");
            assert!(shared.contains(&line), "{line:?} is part of the wider one");
        }
        // And both are told the flow language, which is what makes the narrow draft worth having.
        for instructions in [sent, shared] {
            assert!(instructions.contains("ring_extension"), "the catalogue");
            assert!(instructions.contains("$schema"), "the schema");
        }
        // The placeholder vocabulary is deliberately not the vocabulary of an id, and this test is why
        // it got that way: the first version of the instructions offered "REPLACE-prompt-greeting" as
        // the example, which holds this organisation's real prompt id "prompt-greeting" as a substring.
        // Nothing had leaked — but a check for a leak could not tell the two apart, and an example that
        // reads like a real id is a poor example for the model as well.
        assert!(sent.contains("REPLACE-ME-"), "the placeholder rule");
    }

    #[test]
    fn a_placeholder_draft_is_settled_rather_than_repaired_but_is_not_publishable() {
        // The point of the narrower setting: the model cannot be asked to invent an extension number it
        // was never told, so the references are the administrator's to fill in and the copilot stops
        // instead of spending every attempt on them.
        let mut narrow = Drafting::new(
            "Ring reception, then take a message.",
            Sharing::TheFlowLanguageOnly,
            None,
        )
        .expect("a drafting");
        match narrow.read(&fixture("placeholders.json"), &directory()) {
            Progress::Drafted(draft) => {
                assert_eq!(draft.asked, 1, "it did not spend a second attempt");
                // Settled, and still not publishable: the console shows the issues and the
                // administrator replaces the placeholders.
                assert!(!draft.validation.is_publishable());
                assert!(
                    draft
                        .validation
                        .with_code(IssueCode::UnknownExtension)
                        .count()
                        > 0,
                    "{:?}",
                    draft.validation.issues
                );
            }
            other => panic!("expected a settled draft, got {other:?}"),
        }

        // The same answer under the wider setting IS repaired, because there the model was told the
        // names and so could have got them right. Same fixture, same validator, different setting —
        // which is what proves the branch does something.
        let mut wide = drafting();
        match wide.read(&fixture("placeholders.json"), &directory()) {
            Progress::AskAgain { .. } => {}
            other => panic!("expected a repair under the wider setting, got {other:?}"),
        }
        assert!(
            wide.conversation().turns()[2]
                .text
                .contains("unknown_extension")
        );
    }

    #[test]
    fn a_warning_is_never_a_reason_to_spend_an_attempt() {
        // `is_publishable` allows warnings, so asking the model to fix one would cost a round trip for
        // a flow that was already publishable. Driven off the one definition rather than restated.
        let mut drafting = drafting();
        let warned = drafting.read(&fixture("warning_only.json"), &directory());
        match warned {
            Progress::Drafted(draft) => {
                assert!(draft.validation.is_publishable());
                assert!(
                    draft
                        .validation
                        .issues
                        .iter()
                        .any(|issue| issue.severity == Severity::Warning),
                    "the fixture has to actually warn, or this proves nothing: {:?}",
                    draft.validation.issues
                );
            }
            other => panic!("expected a draft, got {other:?}"),
        }
    }

    #[test]
    fn every_issue_code_is_classified_and_the_two_sides_are_both_populated() {
        // The exhaustive match cannot be checked from outside, so this checks the thing it exists for:
        // that both sides hold the codes they should, and that the directory side is exactly the
        // references. A code moved to the wrong side fails here.
        for code in [
            IssueCode::UnknownExtension,
            IssueCode::UnknownPrompt,
            IssueCode::UnknownMailbox,
            IssueCode::UnknownSchedule,
            IssueCode::UnknownToggle,
            IssueCode::UnknownQueue,
            IssueCode::UnknownTrunk,
            IssueCode::NoOutboundTrunk,
            IssueCode::UnknownVoiceBot,
            IssueCode::UnknownFlow,
            IssueCode::WrongFlowDirection,
            IssueCode::FlowNotLive,
            IssueCode::AmbiguousVoiceBot,
            IssueCode::NoNumbers,
            IssueCode::InvalidNumber,
            IssueCode::EmergencyNumberClaimed,
            IssueCode::InvalidRange,
            IssueCode::OverlappingRanges,
            IssueCode::NumberNotOwned,
            IssueCode::WhatsAppNumberCannotCall,
        ] {
            assert!(
                needs_the_organisations_own_data(code),
                "{code:?} needs something only the organisation's own data supplies"
            );
        }
        for code in [
            IssueCode::GoesToItself,
            IssueCode::NoEntry,
            IssueCode::UnconnectedPort,
            IssueCode::UnknownPort,
            IssueCode::Unreachable,
            IssueCode::InstantCycle,
            IssueCode::OutOfRange,
            IssueCode::MixedDirections,
            IssueCode::QueuePositionIsNotSpoken,
            IssueCode::NoExtensions,
            IssueCode::NoTrunks,
            IssueCode::TrunksBesideEveryOutboundTrunk,
            IssueCode::WhatsAppBesideTrunks,
            IssueCode::InvalidWhatsAppNumber,
            IssueCode::WhatsAppSetting,
            IssueCode::DialToAnotherVariable,
            IssueCode::NoPreparedNumber,
        ] {
            assert!(
                !needs_the_organisations_own_data(code),
                "{code:?} is the flow language, which the model was given"
            );
        }
    }

    #[test]
    fn each_dialect_sends_what_its_provider_publishes_and_never_the_key() {
        for (kind, path, expected) in [
            (
                ProviderKind::OpenAiCompatible,
                "/v1/chat/completions",
                &["\"role\":\"system\"", "\"temperature\":0"][..],
            ),
            (
                ProviderKind::Anthropic,
                "/v1/messages",
                &["\"system\":", "\"max_tokens\":16384"][..],
            ),
        ] {
            let model = model(kind, "https://endpoint.example.test", Some(KEY));
            assert_eq!(
                endpoint_url(&model).expect("an address"),
                format!("https://endpoint.example.test{path}")
            );
            let built = request(&model, drafting().conversation()).expect("a request");
            // A request's `Debug` names a secret header without its value, so it is safe to log whole.
            let debug = format!("{built:?}");
            assert!(!debug.contains(KEY), "the key leaks into {debug}");
            let body = serde_json::to_string(&body_of(&model)).expect("a body");
            for fragment in expected {
                assert!(body.contains(fragment), "{kind:?} body: {body}");
            }
            // The instructions go out whole under both dialects, wherever they sit in the body.
            assert!(body.contains("You draft call flows"), "{kind:?}");
        }
    }

    /// The request body one dialect would send, as JSON. Rebuilt rather than read back out of the
    /// request, whose body is private; the assertions above are about which fields each dialect carries.
    fn body_of(model: &ConfiguredModel) -> Value {
        let conversation = drafting().conversation().clone();
        let turns: Vec<Value> = conversation
            .turns()
            .iter()
            .map(|turn| {
                serde_json::json!({
                    "role": match turn.speaker { Speaker::Us => "user", Speaker::TheModel => "assistant" },
                    "content": turn.text,
                })
            })
            .collect();
        match model.kind {
            ProviderKind::Anthropic => serde_json::json!({
                "model": model.model,
                "max_tokens": ANTHROPIC_MAX_TOKENS,
                "system": conversation.instructions(),
                "messages": turns,
                "temperature": 0,
            }),
            _ => {
                let mut messages = vec![serde_json::json!({
                    "role": "system",
                    "content": conversation.instructions(),
                })];
                messages.extend(turns);
                serde_json::json!({
                    "model": model.model,
                    "messages": messages,
                    "temperature": 0,
                })
            }
        }
    }

    #[test]
    fn each_dialect_reads_its_own_answer_shape() {
        assert_eq!(
            answered_text(
                ProviderKind::OpenAiCompatible,
                br#"{"choices":[{"message":{"content":"{\"flow\":{}}"}}]}"#
            )
            .expect("the text"),
            "{\"flow\":{}}"
        );
        // Blocks that are not text are skipped rather than read as an empty answer, which is what a
        // model that thinks aloud before answering produces.
        assert_eq!(
            answered_text(
                ProviderKind::Anthropic,
                br#"{"content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"{\"flow\":{}}"}]}"#
            )
            .expect("the text"),
            "{\"flow\":{}}"
        );
        // And an answer with nothing readable in it says so rather than looking like an empty draft.
        for (kind, body) in [
            (ProviderKind::OpenAiCompatible, &br#"{"choices":[]}"#[..]),
            (
                ProviderKind::OpenAiCompatible,
                &br#"{"choices":[{"message":{"content":"  "}}]}"#[..],
            ),
            (
                ProviderKind::Anthropic,
                &br#"{"content":[{"type":"thinking","thinking":"hmm"}]}"#[..],
            ),
            (
                ProviderKind::Anthropic,
                &br#"{"stop_reason":"max_tokens"}"#[..],
            ),
        ] {
            assert!(answered_text(kind, body).is_err(), "{kind:?} {body:?}");
        }
    }

    #[tokio::test]
    async fn a_model_set_up_for_something_else_is_refused_before_anything_is_sent() {
        // What an administrator agreed to send a provider is what it may be asked. A summariser is not a
        // copilot, however able the model behind it is: its disclosure said transcripts.
        //
        // The address is one nothing listens on, so reaching it at all would be an Unreachable rather
        // than this — which is what makes the assertion about the refusal and not about the network.
        let mut wrong = model(ProviderKind::Anthropic, "http://127.0.0.1:1", Some(KEY));
        wrong.capability = Capability::LanguageModel;
        let error = ask(&wrong, drafting().conversation())
            .await
            .expect_err("a model set up for something else");
        match &error {
            CopilotError::NotConfigured { model, reason } => {
                assert_eq!(model, "Copilot");
                assert!(reason.contains("language-model"), "{reason}");
            }
            other => panic!("expected a configuration refusal, got {other:?}"),
        }
        // The positive control: the same model, the same unreachable address, set up for drafting. It
        // gets as far as the endpoint, which is what proves the refusal above is about the capability.
        let right = model(ProviderKind::Anthropic, "http://127.0.0.1:1", Some(KEY));
        let reached = ask(&right, drafting().conversation())
            .await
            .expect_err("nothing is listening");
        assert!(
            matches!(reached, CopilotError::Unreachable { .. }),
            "{reached:?}"
        );
    }

    #[tokio::test]
    async fn a_model_on_a_provider_that_cannot_hold_a_conversation_says_so_and_sends_nothing() {
        let mut wrong = model(ProviderKind::Cartesia, "http://127.0.0.1:1", Some(KEY));
        wrong.capability = Capability::FlowCopilot;
        assert_eq!(endpoint_url(&wrong), None);
        let error = ask(&wrong, drafting().conversation())
            .await
            .expect_err("a provider that does not answer questions");
        assert!(
            matches!(error, CopilotError::NotConfigured { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn announcement_endpoints_are_listed_by_id_and_name_and_nothing_else_is_there_to_list() {
        let context = context();
        let wide = Drafting::new("Play the weather.", Sharing::TheDirectory, Some(&context))
            .expect("a drafting");
        let shared = wide.conversation().instructions();
        // The positive control: the section is there, with the endpoint as `id - name`.
        assert!(shared.contains("## Announcement endpoints"), "{shared}");
        assert!(
            shared.contains("endpoint-weather \u{2014} Weather report"),
            "{shared}"
        );
        // An organisation with none is told so, which is what stops a block being drawn at nothing.
        let none = Context {
            announcement_endpoints: Vec::new(),
            ..context.clone()
        };
        let rendered = none.as_prompt();
        assert!(
            rendered.contains("There are none, so do not use a remote announcement block."),
            "{rendered}"
        );
        assert!(!rendered.contains("endpoint-weather"));
        // The narrower disclosure names the kind among the things it was not told, and none of them.
        let narrower = Drafting::new("Play the weather.", Sharing::TheFlowLanguageOnly, None)
            .expect("a drafting");
        let narrow = narrower.conversation().instructions();
        assert!(narrow.contains("announcement endpoints"), "{narrow}");
        assert!(!narrow.contains("Weather report"));
        assert!(!narrow.contains("## Announcement endpoints"));
    }

    #[test]
    fn flows_are_listed_by_id_name_and_direction_and_an_organisation_with_none_is_told_so() {
        let context = context();
        let wide = Drafting::new("Hand over to Dutch.", Sharing::TheDirectory, Some(&context))
            .expect("a drafting");
        let shared = wide.conversation().instructions();
        assert!(shared.contains("## Flows"), "{shared}");
        assert!(
            shared.contains("flow-dutch \u{2014} Dutch line (inbound)"),
            "{shared}"
        );
        let none = Context {
            flows: Vec::new(),
            ..context.clone()
        };
        let rendered = none.as_prompt();
        assert!(
            rendered.contains("There are none, so do not use a go-to-flow block."),
            "{rendered}"
        );
        assert!(!rendered.contains("flow-dutch"));
        // Not under the narrower disclosure, where nothing of the organisation is sent.
        let narrower = Drafting::new("Hand over to Dutch.", Sharing::TheFlowLanguageOnly, None)
            .expect("a drafting");
        assert!(
            !narrower
                .conversation()
                .instructions()
                .contains("Dutch line")
        );
    }

    #[test]
    fn the_same_brief_and_the_same_directory_build_the_same_prompt_byte_for_byte() {
        // Worth pinning rather than assuming: the directory is rendered by walking lists, and the same
        // code written over a `HashMap` would reorder between runs. An unstable prompt would cost an
        // organisation a differently-shaped draft from the same words, and would quietly defeat any
        // caching a provider does on the prefix.
        let one = drafting();
        let two = drafting();
        assert_eq!(
            one.conversation().instructions(),
            two.conversation().instructions()
        );
        assert_eq!(
            one.conversation().turns()[0].text,
            two.conversation().turns()[0].text
        );
        // And the brief really is in there, so the comparison above is not of two empty prompts.
        assert!(
            one.conversation().turns()[0]
                .text
                .contains("welcome greeting"),
            "{}",
            one.conversation().turns()[0].text
        );
    }
}
