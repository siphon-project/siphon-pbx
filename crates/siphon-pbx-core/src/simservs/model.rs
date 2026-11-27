//! The simservs document as far as siphon-pbx can honour it, mapped from and to the element tree.
//!
//! **Nothing is accepted and then ignored.** A document either maps completely onto [`Simservs`] or is
//! refused with a typed [`MapError`] carrying a phrase a person can read ("incoming communication
//! barring is not supported"). The store later renders what it kept and compares it with what was put
//! (`render::equivalent`); this module is the first half of that guarantee, by being strict about what
//! it understands.
//!
//! What maps (TS 24.604 communication diversion, TS 24.607 OIP and OIR):
//!
//! - **CDIV rules** for unconditional (CFU), `busy` (CFB) and `no-answer` (CFNR), one rule of each at
//!   most, each with a `forward-to` target kept exactly as written. `not-reachable` (CFNRc) and
//!   `not-registered` (CFNL) are accepted only alongside a `no-answer` rule with the same target that is
//!   switched the same way, because the PBX has one no-answer behaviour that covers them.
//! - **`NoReplyTimer`**, 5 to 180 seconds.
//! - **Deactivation**: `<rule-deactivated/>` on a rule, and `active="false"` on the service.
//! - **`media`** as `audio` only, which every call the PBX carries already is.
//! - **The notify and reveal settings** of `forward-to`, only at the fixed values in [`FIXED_FLAGS`].
//! - **OIP** read-only: always on, a document may say so but not switch it off.
//! - **OIR** `default-behaviour`, both values, and its `active` switch (the store keeps the default as the
//!   extension's `withhold_caller_id` and refuses a service switched off, which no column holds).
//! - **Anonymous communication rejection** (TS 24.611), written as `incoming-communication-barring` with one
//!   rule whose only condition is `<anonymous/>` (and optionally `<rule-deactivated/>`) and whose only action
//!   is `<allow>false</allow>`. Nothing else is accepted inside incoming barring, which is refused with the
//!   same phrase as before.
//!
//! Everything else is refused: any other incoming communication barring, outgoing communication barring,
//! the `anonymous-communication-rejection` service element, any other service, the identity, anonymous, validity, presence and roaming conditions, more
//! than one rule for one condition, rules that combine conditions, and any element or attribute not
//! listed above.

use super::selector::{COMMON_POLICY_NAMESPACE, DEFAULT_NAMESPACE};
use super::xml::{Element, QualifiedName};

/// The shortest no-reply timer accepted, in seconds.
pub const NO_REPLY_TIMER_MINIMUM_SECONDS: u32 = 5;

/// The longest no-reply timer accepted, in seconds.
pub const NO_REPLY_TIMER_MAXIMUM_SECONDS: u32 = 180;

/// The no-reply timer a document that names none has (TS 24.604).
pub const NO_REPLY_TIMER_DEFAULT_SECONDS: u32 = 20;

/// The `forward-to` settings the PBX has one behaviour for, and the value that behaviour has. A
/// document may omit them or state them at these values; any other value is refused, because the PBX
/// would not do it.
///
/// Read off what a divert sends (`siphon-pbx-control`'s `diversion` module and the divert legs):
///
/// - `notify-caller` is true, which is also the TS 24.604 default: the PBX sends an unanswered caller
///   `181 Call Is Being Forwarded` once per diversion (and nothing at all to a caller a flow has already
///   answered, which cannot be sent a provisional response). It cannot be switched off per user, so false
///   is refused rather than accepted and ignored.
/// - `reveal-identity-to-target` is true: the diverted leg carries `History-Info` and `Diversion` naming
///   the diverting user and the reason, so the target learns whose call it is.
/// - `reveal-identity-to-caller` is false: nothing about the target or the served user is added for the
///   caller.
/// - `notify-served-user` and `notify-served-user-on-outbound-call` are false: the served user is told
///   nothing when a call is diverted.
///
/// The TS 24.604 default of each element is not stated here: it is not known with certainty, which is why
/// the only thing a document can say is the value the PBX has.
pub const FIXED_FLAGS: [(&str, bool); 5] = [
    ("notify-caller", true),
    ("reveal-identity-to-caller", false),
    ("reveal-identity-to-target", true),
    ("notify-served-user", false),
    ("notify-served-user-on-outbound-call", false),
];

const MAXIMUM_TARGET_LENGTH: usize = 255;
const MAXIMUM_IDENTIFIER_LENGTH: usize = 64;

const SERVICE_PRESENTATION: &str = "originating-identity-presentation";
const SERVICE_RESTRICTION: &str = "originating-identity-presentation-restriction";
const SERVICE_DIVERSION: &str = "communication-diversion";
const SERVICE_INCOMING_BARRING: &str = "incoming-communication-barring";

/// When a diversion applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiversionCondition {
    /// Always (call forwarding unconditional): a rule with no condition.
    Unconditional,
    /// The line is busy (`busy`).
    Busy,
    /// The call is not answered in time (`no-answer`).
    NoAnswer,
    /// The line cannot be reached (`not-reachable`).
    NotReachable,
    /// The line is not registered (`not-registered`).
    NotRegistered,
}

impl DiversionCondition {
    /// The element that names this condition in a rule's `conditions`, `None` for the unconditional one.
    pub fn element_name(self) -> Option<&'static str> {
        match self {
            Self::Unconditional => None,
            Self::Busy => Some("busy"),
            Self::NoAnswer => Some("no-answer"),
            Self::NotReachable => Some("not-reachable"),
            Self::NotRegistered => Some("not-registered"),
        }
    }

    fn from_element_name(local: &str) -> Option<Self> {
        [
            Self::Busy,
            Self::NoAnswer,
            Self::NotReachable,
            Self::NotRegistered,
        ]
        .into_iter()
        .find(|condition| condition.element_name() == Some(local))
    }

    fn label(self) -> &'static str {
        match self {
            Self::Unconditional => "unconditional",
            Self::Busy => "busy",
            Self::NoAnswer => "no-answer",
            Self::NotReachable => "not-reachable",
            Self::NotRegistered => "not-registered",
        }
    }
}

/// One diversion rule: where calls go, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiversionRule {
    /// The rule's `id` attribute, unique in the document.
    pub identifier: String,
    /// When it applies.
    pub condition: DiversionCondition,
    /// Whether `<rule-deactivated/>` is set: the rule is kept but does nothing.
    pub deactivated: bool,
    /// Whether the rule says `<media>audio</media>`. It changes nothing a call does, but it is part of
    /// what was written, so it is kept to be written back.
    pub audio_only: bool,
    /// The `forward-to` target as written: `tel:`, `sip:` (often `;user=phone`) or local digits.
    /// Resolving it to a number or an extension is the store's job.
    pub target: String,
}

/// Communication diversion (TS 24.604).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommunicationDiversion {
    /// The service's `active` switch.
    pub active: bool,
    /// How long a call rings before `no-answer` applies.
    pub no_reply_timer_seconds: u32,
    /// The rules, at most one per condition.
    pub rules: Vec<DiversionRule>,
}

impl Default for CommunicationDiversion {
    fn default() -> Self {
        Self {
            active: true,
            no_reply_timer_seconds: NO_REPLY_TIMER_DEFAULT_SECONDS,
            rules: Vec::new(),
        }
    }
}

/// What a caller's identity does when it has not been asked for (TS 24.607 `default-behaviour`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationBehaviour {
    /// `presentation-restricted`: the identity is withheld.
    Restricted,
    /// `presentation-not-restricted`: the identity is shown.
    NotRestricted,
}

impl PresentationBehaviour {
    /// The token the document uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Restricted => "presentation-restricted",
            Self::NotRestricted => "presentation-not-restricted",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        [Self::Restricted, Self::NotRestricted]
            .into_iter()
            .find(|behaviour| behaviour.as_str() == text)
    }
}

/// Originating identity presentation restriction (TS 24.607 OIR).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityRestriction {
    /// The service's `active` switch.
    pub active: bool,
    /// The default behaviour.
    pub default_behaviour: PresentationBehaviour,
}

impl Default for IdentityRestriction {
    fn default() -> Self {
        Self {
            active: true,
            default_behaviour: PresentationBehaviour::NotRestricted,
        }
    }
}

/// The one incoming barring rule the PBX has: reject a call from an anonymous caller (TS 24.611).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnonymousRule {
    /// The rule's `id` attribute, unique in the document.
    pub identifier: String,
    /// Whether `<rule-deactivated/>` is set: the rule is kept but does nothing.
    pub deactivated: bool,
}

/// Incoming communication barring, as far as the PBX has it: anonymous communication rejection, and nothing
/// else (TS 24.611).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingBarring {
    /// The service's `active` switch.
    pub active: bool,
    /// The rule rejecting anonymous callers, when the document has it.
    pub reject_anonymous: Option<AnonymousRule>,
}

impl Default for IncomingBarring {
    fn default() -> Self {
        Self {
            active: true,
            reject_anonymous: None,
        }
    }
}

impl IncomingBarring {
    /// Whether anonymous callers are rejected: the rule is there, switched on, in a service that is on.
    pub fn rejects_anonymous(&self) -> bool {
        self.active
            && self
                .reject_anonymous
                .as_ref()
                .is_some_and(|rule| !rule.deactivated)
    }
}

/// The supported subset of a simservs document. Originating identity presentation is not a field: it is
/// always on, always written, and a document cannot change it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Simservs {
    /// Communication diversion.
    pub communication_diversion: CommunicationDiversion,
    /// Originating identity presentation restriction.
    pub identity_restriction: IdentityRestriction,
    /// Incoming communication barring: anonymous communication rejection.
    pub incoming_barring: IncomingBarring,
}

/// What the PBX cannot do, with the human phrase for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsupported {
    /// TS 24.611 incoming communication barring other than the one rule rejecting anonymous callers.
    IncomingBarring,
    /// TS 24.611 outgoing communication barring.
    OutgoingBarring,
    /// TS 24.611 anonymous communication rejection.
    AnonymousRejection,
    /// Any other simservs service, by element name.
    Service(String),
    /// A condition on who is calling.
    IdentityCondition,
    /// A condition on an anonymous or other-identity caller.
    AnonymousCondition,
    /// A condition on the time of day.
    ValidityCondition,
    /// A condition on presence.
    PresenceCondition,
    /// A condition on roaming.
    RoamingCondition,
    /// Any other condition, by element name.
    Condition(String),
    /// A `media` condition naming anything but audio.
    NonAudioMedia,
    /// More than one `media` condition.
    MultipleMedia,
    /// A rule that names more than one of busy, no-answer, not-reachable and not-registered.
    CombinedConditions,
    /// A second rule for a condition that already has one.
    DuplicateRule(DiversionCondition),
    /// A not-reachable or not-registered rule without a matching no-answer rule.
    FollowsNoAnswer(DiversionCondition),
    /// An action other than `forward-to`.
    Action(String),
    /// A `forward-to` setting at a value the PBX does not have.
    Setting {
        /// The element name.
        name: String,
        /// The value the PBX has.
        fixed: bool,
    },
    /// Switching originating identity presentation off.
    PresentationOff,
    /// An element the supported subset has no place for.
    Element {
        /// The element it was found in.
        parent: &'static str,
        /// Its local name.
        name: String,
    },
    /// An attribute the supported subset has no place for.
    Attribute {
        /// The element it was found on.
        element: &'static str,
        /// Its local name.
        name: String,
    },
}

impl Unsupported {
    /// The sentence for a person, as the `phrase` of an `xcap-error`.
    pub fn phrase(&self) -> String {
        match self {
            Self::IncomingBarring => "incoming communication barring is not supported".to_owned(),
            Self::OutgoingBarring => "outgoing communication barring is not supported".to_owned(),
            Self::AnonymousRejection => {
                "anonymous communication rejection is not supported".to_owned()
            }
            Self::Service(name) => format!("the service {name} is not supported"),
            Self::IdentityCondition => {
                "conditions on the caller's identity are not supported".to_owned()
            }
            Self::AnonymousCondition => {
                "conditions on anonymous or other callers are not supported".to_owned()
            }
            Self::ValidityCondition => {
                "validity (time of day) conditions are not supported".to_owned()
            }
            Self::PresenceCondition => "presence conditions are not supported".to_owned(),
            Self::RoamingCondition => "roaming conditions are not supported".to_owned(),
            Self::Condition(name) => format!("the condition {name} is not supported"),
            Self::NonAudioMedia => "media conditions other than audio are not supported".to_owned(),
            Self::MultipleMedia => "more than one media condition is not supported".to_owned(),
            Self::CombinedConditions => {
                "a rule combining several diversion conditions is not supported".to_owned()
            }
            Self::DuplicateRule(condition) => format!(
                "more than one {} diversion rule is not supported",
                condition.label()
            ),
            Self::FollowsNoAnswer(condition) => format!(
                "a {} diversion is supported only together with a no-answer diversion to the same \
                 target that is switched the same way",
                condition.label()
            ),
            Self::Action(name) => format!("the action {name} is not supported"),
            Self::Setting { name, fixed } => {
                format!("{name} cannot be changed: it is fixed at {fixed}")
            }
            Self::PresentationOff => {
                "originating identity presentation cannot be switched off".to_owned()
            }
            Self::Element { parent, name } => {
                format!("{name} is not supported inside {parent}")
            }
            Self::Attribute { element, name } => {
                format!("the attribute {name} is not supported on {element}")
            }
        }
    }
}

/// Why a document does not map onto [`Simservs`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MapError {
    /// The document asks for something the PBX cannot do (`cannot-insert`).
    #[error("{}", .0.phrase())]
    Unsupported(Unsupported),
    /// A value is out of range or malformed for what it is (`constraint-failure`).
    #[error("{0}")]
    Constraint(String),
    /// The document is not a simservs document (`schema-validation-error`).
    #[error("{0}")]
    Schema(String),
}

impl MapError {
    /// The sentence for a person.
    pub fn phrase(&self) -> String {
        match self {
            Self::Unsupported(unsupported) => unsupported.phrase(),
            Self::Constraint(phrase) | Self::Schema(phrase) => phrase.clone(),
        }
    }
}

fn simservs_name(local: &str) -> QualifiedName {
    QualifiedName::new(DEFAULT_NAMESPACE, local)
}

fn policy_name(local: &str) -> QualifiedName {
    QualifiedName::new(COMMON_POLICY_NAMESPACE, local)
}

fn constraint(phrase: impl Into<String>) -> MapError {
    MapError::Constraint(phrase.into())
}

fn unsupported_element(parent: &'static str, child: &Element) -> MapError {
    MapError::Unsupported(Unsupported::Element {
        parent,
        name: child.name.local.clone(),
    })
}

fn parse_boolean(text: &str) -> Option<bool> {
    match text.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// Refuse every attribute of `element` except the unqualified ones in `allowed`.
fn only_attributes(
    element: &Element,
    label: &'static str,
    allowed: &[&str],
) -> Result<(), MapError> {
    for attribute in &element.attributes {
        let permitted =
            attribute.name.namespace.is_none() && allowed.contains(&attribute.name.local.as_str());
        if !permitted {
            return Err(MapError::Unsupported(Unsupported::Attribute {
                element: label,
                name: attribute.name.local.clone(),
            }));
        }
    }
    Ok(())
}

/// An element that holds only elements: stray text is not part of the schema.
fn no_text(element: &Element, label: &str) -> Result<(), MapError> {
    if element.has_no_text() {
        Ok(())
    } else {
        Err(MapError::Schema(format!(
            "text is not allowed inside {label}"
        )))
    }
}

/// An element that must be empty: no attributes, children or text.
fn empty_element(element: &Element, label: &'static str) -> Result<(), MapError> {
    only_attributes(element, label, &[])?;
    if let Some(child) = element.children.first() {
        return Err(unsupported_element(label, child));
    }
    no_text(element, label)
}

/// The `active` attribute of a service: a boolean that defaults to true.
fn active_attribute(element: &Element, label: &'static str) -> Result<bool, MapError> {
    only_attributes(element, label, &["active"])?;
    match element.plain_attribute("active") {
        None => Ok(true),
        Some(text) => parse_boolean(text).ok_or_else(|| {
            constraint(format!(
                "the active attribute of {label} must be true or false"
            ))
        }),
    }
}

fn read_timer(element: &Element) -> Result<u32, MapError> {
    only_attributes(element, "NoReplyTimer", &[])?;
    if let Some(child) = element.children.first() {
        return Err(unsupported_element("NoReplyTimer", child));
    }
    let seconds: u32 = element
        .text
        .trim()
        .parse()
        .map_err(|_| constraint("the no-reply timer must be a whole number of seconds"))?;
    if (NO_REPLY_TIMER_MINIMUM_SECONDS..=NO_REPLY_TIMER_MAXIMUM_SECONDS).contains(&seconds) {
        Ok(seconds)
    } else {
        Err(constraint(format!(
            "the no-reply timer must be between {NO_REPLY_TIMER_MINIMUM_SECONDS} and \
             {NO_REPLY_TIMER_MAXIMUM_SECONDS} seconds"
        )))
    }
}

/// A forward target must be a `tel:` or `sip:` URI or a dialled number; what it then means is the
/// store's to resolve.
fn check_target(target: &str) -> Result<(), MapError> {
    let well_formed = !target.is_empty()
        && target.len() <= MAXIMUM_TARGET_LENGTH
        && !target.chars().any(|c| c.is_whitespace() || c.is_control());
    let scheme_with_rest = ["tel:", "sip:", "sips:"].iter().any(|scheme| {
        target
            .strip_prefix(scheme)
            .is_some_and(|rest| !rest.is_empty())
    });
    let number = target
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | '*' | '#'));
    if well_formed && (scheme_with_rest || number) {
        Ok(())
    } else {
        Err(constraint(
            "a forward target must be a tel: or sip: URI or a number, without spaces",
        ))
    }
}

/// Whether `text` is an XML NCName, which is what an `xs:ID` is: no colon, no leading digit.
fn is_identifier(text: &str) -> bool {
    let mut characters = text.chars();
    characters
        .next()
        .is_some_and(|first| first.is_alphabetic() || first == '_')
        && characters.all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn read_forward_to(element: &Element) -> Result<String, MapError> {
    only_attributes(element, "forward-to", &[])?;
    no_text(element, "forward-to")?;
    let mut target = None;
    let mut seen_flags: Vec<&str> = Vec::new();
    for child in &element.children {
        if child.name == simservs_name("target") {
            if target.is_some() {
                return Err(constraint("forward-to has more than one target"));
            }
            empty_children(child, "target")?;
            let text = child.text.trim();
            check_target(text)?;
            target = Some(text.to_owned());
        } else if let Some((name, fixed)) = FIXED_FLAGS
            .iter()
            .find(|(name, _)| child.name == simservs_name(name))
        {
            if seen_flags.contains(name) {
                return Err(constraint(format!("{name} appears more than once")));
            }
            seen_flags.push(name);
            empty_children(child, name)?;
            let value = parse_boolean(&child.text)
                .ok_or_else(|| constraint(format!("{name} must be true or false")))?;
            if value != *fixed {
                return Err(MapError::Unsupported(Unsupported::Setting {
                    name: (*name).to_owned(),
                    fixed: *fixed,
                }));
            }
        } else {
            return Err(unsupported_element("forward-to", child));
        }
    }
    target.ok_or_else(|| constraint("forward-to needs a target"))
}

/// A leaf element: no attributes and no child elements.
fn empty_children(element: &Element, label: &'static str) -> Result<(), MapError> {
    only_attributes(element, label, &[])?;
    match element.children.first() {
        Some(child) => Err(unsupported_element(label, child)),
        None => Ok(()),
    }
}

fn read_actions(element: &Element) -> Result<String, MapError> {
    only_attributes(element, "actions", &[])?;
    no_text(element, "actions")?;
    let mut target = None;
    for child in &element.children {
        if child.name == simservs_name("forward-to") {
            if target.is_some() {
                return Err(constraint("a rule has more than one forward-to"));
            }
            target = Some(read_forward_to(child)?);
        } else {
            return Err(MapError::Unsupported(Unsupported::Action(
                child.name.local.clone(),
            )));
        }
    }
    target.ok_or_else(|| constraint("a diversion rule needs a forward-to action"))
}

struct Conditions {
    condition: DiversionCondition,
    deactivated: bool,
    audio_only: bool,
}

fn refused_condition(child: &Element) -> Unsupported {
    match child.name.local.as_str() {
        "identity" => Unsupported::IdentityCondition,
        "anonymous" | "other-identity" => Unsupported::AnonymousCondition,
        "validity" => Unsupported::ValidityCondition,
        "presence-status" => Unsupported::PresenceCondition,
        "roaming" => Unsupported::RoamingCondition,
        other => Unsupported::Condition(other.to_owned()),
    }
}

fn read_conditions(element: Option<&Element>) -> Result<Conditions, MapError> {
    let mut conditions = Conditions {
        condition: DiversionCondition::Unconditional,
        deactivated: false,
        audio_only: false,
    };
    let Some(element) = element else {
        return Ok(conditions);
    };
    only_attributes(element, "conditions", &[])?;
    no_text(element, "conditions")?;
    let mut named: Vec<DiversionCondition> = Vec::new();
    for child in &element.children {
        let in_simservs = child.name.namespace.as_deref() == Some(DEFAULT_NAMESPACE);
        if in_simservs {
            if let Some(condition) = DiversionCondition::from_element_name(&child.name.local) {
                empty_element(child, condition.label())?;
                if named.contains(&condition) {
                    return Err(constraint(format!(
                        "{} appears more than once",
                        condition.label()
                    )));
                }
                named.push(condition);
                continue;
            }
            match child.name.local.as_str() {
                "rule-deactivated" => {
                    empty_element(child, "rule-deactivated")?;
                    if conditions.deactivated {
                        return Err(constraint("rule-deactivated appears more than once"));
                    }
                    conditions.deactivated = true;
                    continue;
                }
                "media" => {
                    empty_children(child, "media")?;
                    if conditions.audio_only {
                        return Err(MapError::Unsupported(Unsupported::MultipleMedia));
                    }
                    if child.text.trim() != "audio" {
                        return Err(MapError::Unsupported(Unsupported::NonAudioMedia));
                    }
                    conditions.audio_only = true;
                    continue;
                }
                _ => {}
            }
        }
        return Err(MapError::Unsupported(refused_condition(child)));
    }
    match named.as_slice() {
        [] => {}
        [only] => conditions.condition = *only,
        _ => return Err(MapError::Unsupported(Unsupported::CombinedConditions)),
    }
    Ok(conditions)
}

fn read_rule(element: &Element) -> Result<DiversionRule, MapError> {
    only_attributes(element, "rule", &["id"])?;
    no_text(element, "rule")?;
    let identifier = element
        .plain_attribute("id")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| constraint("a rule needs an id"))?;
    if identifier.len() > MAXIMUM_IDENTIFIER_LENGTH {
        return Err(constraint(format!(
            "a rule id is at most {MAXIMUM_IDENTIFIER_LENGTH} characters"
        )));
    }
    let mut conditions = None;
    let mut actions = None;
    for child in &element.children {
        let slot = if child.name == policy_name("conditions") {
            &mut conditions
        } else if child.name == policy_name("actions") {
            &mut actions
        } else {
            return Err(unsupported_element("rule", child));
        };
        if slot.replace(child).is_some() {
            return Err(constraint(format!(
                "a rule has more than one {}",
                child.name.local
            )));
        }
    }
    let read = read_conditions(conditions)?;
    let target =
        read_actions(actions.ok_or_else(|| constraint("a rule needs an actions element"))?)?;
    Ok(DiversionRule {
        identifier: identifier.to_owned(),
        condition: read.condition,
        deactivated: read.deactivated,
        audio_only: read.audio_only,
        target,
    })
}

fn read_diversion(element: &Element) -> Result<CommunicationDiversion, MapError> {
    let active = active_attribute(element, SERVICE_DIVERSION)?;
    no_text(element, SERVICE_DIVERSION)?;
    let mut timer = None;
    let mut ruleset = None;
    for child in &element.children {
        if child.name == simservs_name("NoReplyTimer") {
            if timer.is_some() {
                return Err(constraint("NoReplyTimer appears more than once"));
            }
            timer = Some(read_timer(child)?);
        } else if child.name == policy_name("ruleset") {
            if ruleset.is_some() {
                return Err(constraint("ruleset appears more than once"));
            }
            ruleset = Some(child);
        } else {
            return Err(unsupported_element(SERVICE_DIVERSION, child));
        }
    }
    let mut rules = Vec::new();
    if let Some(ruleset) = ruleset {
        only_attributes(ruleset, "ruleset", &[])?;
        no_text(ruleset, "ruleset")?;
        for child in &ruleset.children {
            if child.name != policy_name("rule") {
                return Err(unsupported_element("ruleset", child));
            }
            rules.push(read_rule(child)?);
        }
    }
    let diversion = CommunicationDiversion {
        active,
        no_reply_timer_seconds: timer.unwrap_or(NO_REPLY_TIMER_DEFAULT_SECONDS),
        rules,
    };
    diversion.validate()?;
    Ok(diversion)
}

impl CommunicationDiversion {
    /// Check the rules against each other: unique ids, one rule per condition, and a not-reachable or
    /// not-registered rule only beside a no-answer rule with the same target and switch.
    pub fn validate(&self) -> Result<(), MapError> {
        if !(NO_REPLY_TIMER_MINIMUM_SECONDS..=NO_REPLY_TIMER_MAXIMUM_SECONDS)
            .contains(&self.no_reply_timer_seconds)
        {
            return Err(constraint(format!(
                "the no-reply timer must be between {NO_REPLY_TIMER_MINIMUM_SECONDS} and \
                 {NO_REPLY_TIMER_MAXIMUM_SECONDS} seconds"
            )));
        }
        for (index, rule) in self.rules.iter().enumerate() {
            // The id is an XML ID in the common-policy schema, so it has to be a name.
            if !is_identifier(&rule.identifier) {
                return Err(constraint(
                    "a rule id must start with a letter or underscore and use only letters, digits, \
                     dots, hyphens and underscores",
                ));
            }
            let earlier = &self.rules[..index];
            if earlier
                .iter()
                .any(|other| other.identifier == rule.identifier)
            {
                return Err(constraint("rule ids must be unique"));
            }
            if earlier
                .iter()
                .any(|other| other.condition == rule.condition)
            {
                return Err(MapError::Unsupported(Unsupported::DuplicateRule(
                    rule.condition,
                )));
            }
        }
        let no_answer = self
            .rules
            .iter()
            .find(|rule| rule.condition == DiversionCondition::NoAnswer);
        for rule in &self.rules {
            let follows = matches!(
                rule.condition,
                DiversionCondition::NotReachable | DiversionCondition::NotRegistered
            );
            let covered = no_answer.is_some_and(|primary| {
                primary.target == rule.target && primary.deactivated == rule.deactivated
            });
            if follows && !covered {
                return Err(MapError::Unsupported(Unsupported::FollowsNoAnswer(
                    rule.condition,
                )));
            }
        }
        Ok(())
    }
}

fn read_presentation(element: &Element) -> Result<(), MapError> {
    if !active_attribute(element, SERVICE_PRESENTATION)? {
        return Err(MapError::Unsupported(Unsupported::PresentationOff));
    }
    no_text(element, SERVICE_PRESENTATION)?;
    match element.children.first() {
        Some(child) => Err(unsupported_element(SERVICE_PRESENTATION, child)),
        None => Ok(()),
    }
}

fn read_restriction(element: &Element) -> Result<IdentityRestriction, MapError> {
    let active = active_attribute(element, SERVICE_RESTRICTION)?;
    no_text(element, SERVICE_RESTRICTION)?;
    let mut behaviour = None;
    for child in &element.children {
        if child.name == simservs_name("default-behaviour") {
            if behaviour.is_some() {
                return Err(constraint("default-behaviour appears more than once"));
            }
            empty_children(child, "default-behaviour")?;
            behaviour = Some(PresentationBehaviour::parse(child.text.trim()).ok_or_else(|| {
                constraint(
                    "default-behaviour must be presentation-restricted or presentation-not-restricted",
                )
            })?);
        } else {
            return Err(unsupported_element(SERVICE_RESTRICTION, child));
        }
    }
    Ok(IdentityRestriction {
        active,
        default_behaviour: behaviour.unwrap_or(IdentityRestriction::default().default_behaviour),
    })
}

/// The rule that rejects anonymous callers: conditions `<anonymous/>` and optionally `<rule-deactivated/>`,
/// action `<allow>false</allow>`. Anything else in it is incoming barring the PBX does not have.
fn read_anonymous_rule(element: &Element) -> Result<AnonymousRule, MapError> {
    let unsupported = || MapError::Unsupported(Unsupported::IncomingBarring);
    only_attributes(element, "rule", &["id"])?;
    no_text(element, "rule")?;
    let identifier = element
        .plain_attribute("id")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| constraint("a rule needs an id"))?;
    if identifier.len() > MAXIMUM_IDENTIFIER_LENGTH {
        return Err(constraint(format!(
            "a rule id is at most {MAXIMUM_IDENTIFIER_LENGTH} characters"
        )));
    }
    let mut conditions = None;
    let mut actions = None;
    for child in &element.children {
        let slot = if child.name == policy_name("conditions") {
            &mut conditions
        } else if child.name == policy_name("actions") {
            &mut actions
        } else {
            return Err(unsupported());
        };
        if slot.replace(child).is_some() {
            return Err(constraint(format!(
                "a rule has more than one {}",
                child.name.local
            )));
        }
    }
    let conditions = conditions.ok_or_else(unsupported)?;
    only_attributes(conditions, "conditions", &[])?;
    no_text(conditions, "conditions")?;
    let mut anonymous = false;
    let mut deactivated = false;
    for child in &conditions.children {
        if child.name == simservs_name("anonymous") {
            empty_element(child, "anonymous")?;
            if std::mem::replace(&mut anonymous, true) {
                return Err(constraint("anonymous appears more than once"));
            }
        } else if child.name == simservs_name("rule-deactivated") {
            empty_element(child, "rule-deactivated")?;
            if std::mem::replace(&mut deactivated, true) {
                return Err(constraint("rule-deactivated appears more than once"));
            }
        } else {
            return Err(unsupported());
        }
    }
    if !anonymous {
        return Err(unsupported());
    }
    let actions = actions.ok_or_else(unsupported)?;
    only_attributes(actions, "actions", &[])?;
    no_text(actions, "actions")?;
    let mut allow = None;
    for child in &actions.children {
        if child.name != simservs_name("allow") || allow.is_some() {
            return Err(unsupported());
        }
        empty_children(child, "allow")?;
        allow = Some(
            parse_boolean(&child.text).ok_or_else(|| constraint("allow must be true or false"))?,
        );
    }
    // Allowing anonymous callers is what every line does without a rule, and the document would not read
    // back as the same rule; only the barring one is kept.
    if allow != Some(false) {
        return Err(unsupported());
    }
    Ok(AnonymousRule {
        identifier: identifier.to_owned(),
        deactivated,
    })
}

fn read_incoming_barring(element: &Element) -> Result<IncomingBarring, MapError> {
    let unsupported = || MapError::Unsupported(Unsupported::IncomingBarring);
    let active = active_attribute(element, SERVICE_INCOMING_BARRING)?;
    no_text(element, SERVICE_INCOMING_BARRING)?;
    let mut ruleset = None;
    for child in &element.children {
        if child.name != policy_name("ruleset") {
            return Err(unsupported());
        }
        if ruleset.replace(child).is_some() {
            return Err(constraint("ruleset appears more than once"));
        }
    }
    let mut rule = None;
    if let Some(ruleset) = ruleset {
        only_attributes(ruleset, "ruleset", &[])?;
        no_text(ruleset, "ruleset")?;
        for child in &ruleset.children {
            // A second rule, of any kind, is barring the PBX does not have.
            if child.name != policy_name("rule") || rule.is_some() {
                return Err(unsupported());
            }
            rule = Some(read_anonymous_rule(child)?);
        }
    }
    Ok(IncomingBarring {
        active,
        reject_anonymous: rule,
    })
}

impl Simservs {
    /// Map a parsed document. Anything the PBX cannot honour is a [`MapError`]; nothing is dropped.
    pub fn from_tree(root: &Element) -> Result<Self, MapError> {
        if root.name != simservs_name("simservs") {
            return Err(MapError::Schema(
                "the document element must be simservs in the simservs namespace".to_owned(),
            ));
        }
        only_attributes(root, "simservs", &[])?;
        no_text(root, "simservs")?;
        let mut model = Simservs::default();
        let mut seen: Vec<&str> = Vec::new();
        for child in &root.children {
            if child.name.namespace.as_deref() != Some(DEFAULT_NAMESPACE) {
                return Err(MapError::Unsupported(Unsupported::Service(
                    child.name.local.clone(),
                )));
            }
            let service = child.name.local.as_str();
            let known = [
                SERVICE_PRESENTATION,
                SERVICE_RESTRICTION,
                SERVICE_DIVERSION,
                SERVICE_INCOMING_BARRING,
            ];
            if known.contains(&service) && seen.contains(&service) {
                return Err(constraint(format!("{service} appears more than once")));
            }
            match service {
                SERVICE_PRESENTATION => read_presentation(child)?,
                SERVICE_RESTRICTION => model.identity_restriction = read_restriction(child)?,
                SERVICE_DIVERSION => model.communication_diversion = read_diversion(child)?,
                SERVICE_INCOMING_BARRING => model.incoming_barring = read_incoming_barring(child)?,
                "outgoing-communication-barring" => {
                    return Err(MapError::Unsupported(Unsupported::OutgoingBarring));
                }
                "anonymous-communication-rejection" => {
                    return Err(MapError::Unsupported(Unsupported::AnonymousRejection));
                }
                other => {
                    return Err(MapError::Unsupported(Unsupported::Service(
                        other.to_owned(),
                    )));
                }
            }
            seen.push(service);
        }
        // Rule ids are XML IDs, unique in the whole document: across services, not only within one.
        if let Some(rule) = &model.incoming_barring.reject_anonymous
            && !is_identifier(&rule.identifier)
        {
            return Err(constraint(
                "a rule id must start with a letter or underscore and use only letters, digits, \
                 dots, hyphens and underscores",
            ));
        }
        if let Some(rule) = &model.incoming_barring.reject_anonymous
            && model
                .communication_diversion
                .rules
                .iter()
                .any(|other| other.identifier == rule.identifier)
        {
            return Err(constraint("rule ids must be unique"));
        }
        Ok(model)
    }

    /// The document tree for this model, with every service written.
    pub fn to_tree(&self) -> Element {
        let diversion = &self.communication_diversion;
        let mut ruleset = Element::new(COMMON_POLICY_NAMESPACE, "ruleset");
        let mut rules: Vec<&DiversionRule> = diversion.rules.iter().collect();
        rules.sort_by_key(|rule| rule.condition);
        for rule in rules {
            let mut conditions = Element::new(COMMON_POLICY_NAMESPACE, "conditions");
            if let Some(name) = rule.condition.element_name() {
                conditions = conditions.with_child(Element::new(DEFAULT_NAMESPACE, name));
            }
            if rule.deactivated {
                conditions =
                    conditions.with_child(Element::new(DEFAULT_NAMESPACE, "rule-deactivated"));
            }
            if rule.audio_only {
                conditions = conditions
                    .with_child(Element::new(DEFAULT_NAMESPACE, "media").with_text("audio"));
            }
            let forward = Element::new(DEFAULT_NAMESPACE, "forward-to")
                .with_child(Element::new(DEFAULT_NAMESPACE, "target").with_text(&rule.target));
            ruleset = ruleset.with_child(
                Element::new(COMMON_POLICY_NAMESPACE, "rule")
                    .with_attribute("id", &rule.identifier)
                    .with_child(conditions)
                    .with_child(
                        Element::new(COMMON_POLICY_NAMESPACE, "actions").with_child(forward),
                    ),
            );
        }
        let restriction = &self.identity_restriction;
        let mut barring_rules = Element::new(COMMON_POLICY_NAMESPACE, "ruleset");
        if let Some(rule) = &self.incoming_barring.reject_anonymous {
            let mut conditions = Element::new(COMMON_POLICY_NAMESPACE, "conditions")
                .with_child(Element::new(DEFAULT_NAMESPACE, "anonymous"));
            if rule.deactivated {
                conditions =
                    conditions.with_child(Element::new(DEFAULT_NAMESPACE, "rule-deactivated"));
            }
            barring_rules =
                barring_rules.with_child(
                    Element::new(COMMON_POLICY_NAMESPACE, "rule")
                        .with_attribute("id", &rule.identifier)
                        .with_child(conditions)
                        .with_child(Element::new(COMMON_POLICY_NAMESPACE, "actions").with_child(
                            Element::new(DEFAULT_NAMESPACE, "allow").with_text("false"),
                        )),
                );
        }
        Element::new(DEFAULT_NAMESPACE, "simservs")
            .with_child(
                Element::new(DEFAULT_NAMESPACE, SERVICE_PRESENTATION)
                    .with_attribute("active", "true"),
            )
            .with_child(
                Element::new(DEFAULT_NAMESPACE, SERVICE_RESTRICTION)
                    .with_attribute("active", boolean_text(restriction.active))
                    .with_child(
                        Element::new(DEFAULT_NAMESPACE, "default-behaviour")
                            .with_text(restriction.default_behaviour.as_str()),
                    ),
            )
            .with_child(
                Element::new(DEFAULT_NAMESPACE, SERVICE_DIVERSION)
                    .with_attribute("active", boolean_text(diversion.active))
                    .with_child(
                        Element::new(DEFAULT_NAMESPACE, "NoReplyTimer")
                            .with_text(&diversion.no_reply_timer_seconds.to_string()),
                    )
                    .with_child(ruleset),
            )
            .with_child(
                Element::new(DEFAULT_NAMESPACE, SERVICE_INCOMING_BARRING)
                    .with_attribute("active", boolean_text(self.incoming_barring.active))
                    .with_child(barring_rules),
            )
    }
}

fn boolean_text(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy">"#;

    fn map(body: &str) -> Result<Simservs, MapError> {
        let document = format!("{HEAD}{body}</simservs>");
        Simservs::from_tree(&Element::parse(document.as_bytes()).unwrap())
    }

    fn diversion(inner: &str) -> String {
        format!(
            r#"<communication-diversion active="true"><cp:ruleset>{inner}</cp:ruleset></communication-diversion>"#
        )
    }

    fn rule(identifier: &str, condition: &str, target: &str) -> String {
        format!(
            r#"<cp:rule id="{identifier}"><cp:conditions>{condition}</cp:conditions><cp:actions><forward-to><target>{target}</target></forward-to></cp:actions></cp:rule>"#
        )
    }

    fn refused(body: &str) -> Unsupported {
        match map(body) {
            Err(MapError::Unsupported(unsupported)) => unsupported,
            other => panic!("expected an unsupported refusal, got {other:?}"),
        }
    }

    fn constraint_phrase(body: &str) -> String {
        match map(body) {
            Err(MapError::Constraint(phrase)) => phrase,
            other => panic!("expected a constraint failure, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_document_maps_to_the_defaults() {
        let model = map("").unwrap();
        assert_eq!(model, Simservs::default());
        assert!(model.communication_diversion.active);
        assert_eq!(model.communication_diversion.no_reply_timer_seconds, 20);
        assert_eq!(
            model.identity_restriction.default_behaviour,
            PresentationBehaviour::NotRestricted
        );
    }

    #[test]
    fn maps_each_supported_condition_with_its_target_kept_as_written() {
        let targets = [
            ("", DiversionCondition::Unconditional, "tel:+15550100"),
            (
                "<busy/>",
                DiversionCondition::Busy,
                "sip:+15550101@pbx.example.test;user=phone",
            ),
            ("<no-answer/>", DiversionCondition::NoAnswer, "0101"),
        ];
        for (condition, expected, target) in targets {
            let model = map(&diversion(&rule("r", condition, target))).unwrap();
            let rules = model.communication_diversion.rules;
            assert_eq!(rules.len(), 1, "{condition}");
            assert_eq!(rules[0].condition, expected);
            assert_eq!(rules[0].target, target);
            assert!(!rules[0].deactivated && !rules[0].audio_only);
        }
    }

    #[test]
    fn a_rule_with_no_conditions_element_is_unconditional() {
        let body = diversion(
            r#"<cp:rule id="r"><cp:actions><forward-to><target>tel:+15550100</target></forward-to></cp:actions></cp:rule>"#,
        );
        let model = map(&body).unwrap();
        assert_eq!(
            model.communication_diversion.rules[0].condition,
            DiversionCondition::Unconditional
        );
    }

    #[test]
    fn not_reachable_and_not_registered_need_a_matching_no_answer_rule() {
        let both = diversion(&format!(
            "{}{}{}",
            rule("a", "<no-answer/>", "tel:+15550100"),
            rule("b", "<not-reachable/>", "tel:+15550100"),
            rule("c", "<not-registered/>", "tel:+15550100"),
        ));
        let model = map(&both).unwrap();
        assert_eq!(model.communication_diversion.rules.len(), 3);
        // Without the no-answer rule, with a different target, and with a different switch: refused.
        for (case, body) in [
            (
                "alone",
                diversion(&rule("b", "<not-reachable/>", "tel:+15550100")),
            ),
            (
                "different target",
                diversion(&format!(
                    "{}{}",
                    rule("a", "<no-answer/>", "tel:+15550199"),
                    rule("b", "<not-registered/>", "tel:+15550100")
                )),
            ),
            (
                "different switch",
                diversion(&format!(
                    "{}{}",
                    rule("a", "<no-answer/><rule-deactivated/>", "tel:+15550100"),
                    rule("b", "<not-reachable/>", "tel:+15550100")
                )),
            ),
        ] {
            assert!(
                matches!(refused(&body), Unsupported::FollowsNoAnswer(_)),
                "{case}"
            );
        }
        let phrase = refused(&diversion(&rule("b", "<not-reachable/>", "tel:+15550100"))).phrase();
        assert!(
            phrase.contains("not-reachable") && phrase.contains("no-answer"),
            "{phrase}"
        );
    }

    #[test]
    fn rule_deactivated_and_audio_media_map_and_service_active_false_maps() {
        let body = format!(
            r#"<communication-diversion active="false"><NoReplyTimer>30</NoReplyTimer><cp:ruleset>{}</cp:ruleset></communication-diversion>"#,
            rule(
                "r",
                "<busy/><rule-deactivated/><media>audio</media>",
                "tel:+15550100"
            )
        );
        let diversion = map(&body).unwrap().communication_diversion;
        assert!(!diversion.active);
        assert_eq!(diversion.no_reply_timer_seconds, 30);
        assert!(diversion.rules[0].deactivated);
        assert!(diversion.rules[0].audio_only);
    }

    #[test]
    fn the_no_reply_timer_accepts_5_to_180_and_refuses_the_rest() {
        for seconds in [5, 20, 120, 121, 180] {
            let body = format!(
                "<communication-diversion><NoReplyTimer>{seconds}</NoReplyTimer></communication-diversion>"
            );
            assert_eq!(
                map(&body)
                    .unwrap()
                    .communication_diversion
                    .no_reply_timer_seconds,
                seconds
            );
        }
        for text in ["4", "181", "0", "-1", "abc", "", "20.5", "9999999999"] {
            let body = format!(
                "<communication-diversion><NoReplyTimer>{text}</NoReplyTimer></communication-diversion>"
            );
            let phrase = constraint_phrase(&body);
            assert!(phrase.contains("no-reply timer"), "{text}: {phrase}");
        }
        assert!(constraint_phrase("<communication-diversion><NoReplyTimer>181</NoReplyTimer></communication-diversion>").contains("between 5 and 180"));
    }

    #[test]
    fn the_flags_are_accepted_at_their_fixed_values_and_absent_alike() {
        let at_fixed = rule_with_flags(
            "<notify-caller>true</notify-caller><reveal-identity-to-caller>false</reveal-identity-to-caller><reveal-identity-to-target>1</reveal-identity-to-target><notify-served-user>false</notify-served-user><notify-served-user-on-outbound-call>false</notify-served-user-on-outbound-call>",
        );
        assert!(map(&diversion(&at_fixed)).is_ok());
        // Every flag, each at the other value, is refused and names itself.
        for (name, fixed) in FIXED_FLAGS {
            let other = !fixed;
            let changed = rule_with_flags(&format!("<{name}>{other}</{name}>"));
            match refused(&diversion(&changed)) {
                Unsupported::Setting {
                    name: refused_name,
                    fixed: refused_fixed,
                } => {
                    assert_eq!(refused_name, name);
                    assert_eq!(refused_fixed, fixed);
                }
                unexpected => panic!("{name}: {unexpected:?}"),
            }
            // Positive control: the same element at its fixed value is accepted.
            let same = rule_with_flags(&format!("<{name}>{fixed}</{name}>"));
            assert!(map(&diversion(&same)).is_ok(), "{name}");
        }
        assert!(
            constraint_phrase(&diversion(&rule_with_flags(
                "<notify-caller>maybe</notify-caller>"
            )))
            .contains("notify-caller")
        );
    }

    #[test]
    fn notify_caller_true_is_accepted_as_the_ts_24_604_default_and_false_is_refused() {
        // True is what a handset writes and what an absent element means; the PBX sends the 181 for it.
        assert!(map(&diversion(&rule_with_flags(""))).is_ok());
        assert!(
            map(&diversion(&rule_with_flags(
                "<notify-caller>true</notify-caller>"
            )))
            .is_ok()
        );
        assert!(
            map(&diversion(&rule_with_flags(
                "<notify-caller>1</notify-caller>"
            )))
            .is_ok()
        );
        // The control: false cannot be honoured, so it is refused by name and not accepted and ignored.
        match refused(&diversion(&rule_with_flags(
            "<notify-caller>false</notify-caller>",
        ))) {
            Unsupported::Setting { name, fixed } => {
                assert_eq!(name, "notify-caller");
                assert!(fixed);
            }
            unexpected => panic!("{unexpected:?}"),
        }
    }

    fn rule_with_flags(flags: &str) -> String {
        format!(
            r#"<cp:rule id="r"><cp:conditions/><cp:actions><forward-to><target>tel:+15550100</target>{flags}</forward-to></cp:actions></cp:rule>"#
        )
    }

    fn barring(rule: &str) -> String {
        format!(
            r#"<incoming-communication-barring active="true"><cp:ruleset>{rule}</cp:ruleset></incoming-communication-barring>"#
        )
    }

    fn acr_rule(identifier: &str, conditions: &str, actions: &str) -> String {
        format!(
            r#"<cp:rule id="{identifier}"><cp:conditions>{conditions}</cp:conditions><cp:actions>{actions}</cp:actions></cp:rule>"#
        )
    }

    #[test]
    fn the_anonymous_communication_rejection_rule_maps_and_every_other_barring_is_refused_with_its_phrase()
     {
        let accepted = map(&barring(&acr_rule(
            "rule1",
            "<anonymous/>",
            "<allow>false</allow>",
        )))
        .unwrap()
        .incoming_barring;
        assert!(accepted.rejects_anonymous());
        assert_eq!(
            accepted
                .reject_anonymous
                .as_ref()
                .map(|rule| rule.identifier.as_str()),
            Some("rule1")
        );
        // No rule, and an empty element, are the service with nothing barred.
        for body in [barring(""), "<incoming-communication-barring/>".to_owned()] {
            let empty = map(&body).unwrap().incoming_barring;
            assert!(!empty.rejects_anonymous(), "{body}");
            assert!(empty.reject_anonymous.is_none());
        }
        // A deactivated rule, and a switched-off service, are kept and do not reject.
        let deactivated = map(&barring(&acr_rule(
            "r",
            "<anonymous/><rule-deactivated/>",
            "<allow>false</allow>",
        )))
        .unwrap()
        .incoming_barring;
        assert!(!deactivated.rejects_anonymous() && deactivated.reject_anonymous.is_some());
        let off = map(&format!(
            r#"<incoming-communication-barring active="false"><cp:ruleset>{}</cp:ruleset></incoming-communication-barring>"#,
            acr_rule("r", "<anonymous/>", "<allow>false</allow>")
        ))
        .unwrap()
        .incoming_barring;
        assert!(!off.active && !off.rejects_anonymous());
        // Every other barring keeps the refusal and its phrase, whatever it is.
        let phrase = "incoming communication barring is not supported";
        for (case, body) in [
            (
                "identity",
                barring(&acr_rule(
                    "r",
                    "<cp:identity><cp:one id=\"sip:+15550123@example.test\"/></cp:identity>",
                    "<allow>false</allow>",
                )),
            ),
            (
                "anonymous and another condition",
                barring(&acr_rule(
                    "r",
                    "<anonymous/><roaming/>",
                    "<allow>false</allow>",
                )),
            ),
            (
                "no condition",
                barring(&acr_rule("r", "", "<allow>false</allow>")),
            ),
            (
                "allow true",
                barring(&acr_rule("r", "<anonymous/>", "<allow>true</allow>")),
            ),
            (
                "another action",
                barring(&acr_rule(
                    "r",
                    "<anonymous/>",
                    "<allow>false</allow><forward-to><target>tel:+15550100</target></forward-to>",
                )),
            ),
            (
                "two rules",
                barring(&format!(
                    "{}{}",
                    acr_rule("a", "<anonymous/>", "<allow>false</allow>"),
                    acr_rule("b", "<busy/>", "<allow>false</allow>")
                )),
            ),
            (
                "other element",
                "<incoming-communication-barring><x/></incoming-communication-barring>".to_owned(),
            ),
        ] {
            assert_eq!(refused(&body).phrase(), phrase, "{case}");
        }
        // The other barring service and the service element for ACR stay refused too.
        assert_eq!(
            refused("<outgoing-communication-barring/>").phrase(),
            "outgoing communication barring is not supported"
        );
        assert_eq!(
            refused("<anonymous-communication-rejection active=\"true\"/>").phrase(),
            "anonymous communication rejection is not supported"
        );
    }

    #[test]
    fn a_barring_rule_may_not_share_an_id_with_a_diversion_rule() {
        let body = format!(
            "{}{}",
            diversion(&rule("same", "", "tel:+15550100")),
            barring(&acr_rule("same", "<anonymous/>", "<allow>false</allow>"))
        );
        assert_eq!(constraint_phrase(&body), "rule ids must be unique");
        // The control: the same two rules with their own ids are accepted.
        let body = format!(
            "{}{}",
            diversion(&rule("one", "", "tel:+15550100")),
            barring(&acr_rule("two", "<anonymous/>", "<allow>false</allow>"))
        );
        assert!(map(&body).is_ok());
    }

    #[test]
    fn oip_is_read_only_and_always_on() {
        assert!(map("<originating-identity-presentation/>").is_ok());
        assert!(map(r#"<originating-identity-presentation active="true"/>"#).is_ok());
        assert_eq!(
            refused(r#"<originating-identity-presentation active="false"/>"#),
            Unsupported::PresentationOff
        );
        assert!(matches!(
            refused("<originating-identity-presentation><x/></originating-identity-presentation>"),
            Unsupported::Element { .. }
        ));
    }

    #[test]
    fn oir_maps_both_default_behaviours_and_its_switch() {
        for behaviour in [
            PresentationBehaviour::Restricted,
            PresentationBehaviour::NotRestricted,
        ] {
            let body = format!(
                r#"<originating-identity-presentation-restriction active="true"><default-behaviour>{}</default-behaviour></originating-identity-presentation-restriction>"#,
                behaviour.as_str()
            );
            let restriction = map(&body).unwrap().identity_restriction;
            assert_eq!(restriction.default_behaviour, behaviour);
            assert!(restriction.active);
        }
        let off = map(r#"<originating-identity-presentation-restriction active="false"/>"#)
            .unwrap()
            .identity_restriction;
        assert!(!off.active);
        assert_eq!(off.default_behaviour, PresentationBehaviour::NotRestricted);
        let phrase = constraint_phrase(
            "<originating-identity-presentation-restriction><default-behaviour>hidden</default-behaviour></originating-identity-presentation-restriction>",
        );
        assert!(phrase.contains("default-behaviour"), "{phrase}");
    }

    #[test]
    fn barring_and_rejection_are_refused_with_their_own_phrase() {
        for (element, expected, words) in [
            (
                "outgoing-communication-barring",
                Unsupported::OutgoingBarring,
                "outgoing communication barring",
            ),
            (
                "anonymous-communication-rejection",
                Unsupported::AnonymousRejection,
                "anonymous communication rejection",
            ),
        ] {
            let body = format!(r#"<{element} active="false"><cp:ruleset/></{element}>"#);
            let unsupported = refused(&body);
            assert_eq!(unsupported, expected);
            assert_eq!(unsupported.phrase(), format!("{words} is not supported"));
        }
        // Incoming barring is refused for any rule but the one rejecting anonymous callers: a rule barring one
        // identity, with the same shape otherwise.
        let by_identity = barring(&acr_rule(
            "r",
            "<cp:identity><cp:one id=\"sip:+15550123@example.test\"/></cp:identity>",
            "<allow>false</allow>",
        ));
        let unsupported = refused(&by_identity);
        assert_eq!(unsupported, Unsupported::IncomingBarring);
        assert_eq!(
            unsupported.phrase(),
            "incoming communication barring is not supported"
        );
        // Positive control: a supported service in the same position is accepted.
        assert!(map("<communication-diversion/>").is_ok());
        assert!(map(&barring("")).is_ok());
    }

    #[test]
    fn other_services_and_foreign_elements_are_refused_by_name() {
        assert_eq!(
            refused("<terminating-identity-presentation/>"),
            Unsupported::Service("terminating-identity-presentation".to_owned())
        );
        assert_eq!(
            refused(r#"<x xmlns="urn:other"/>"#),
            Unsupported::Service("x".to_owned())
        );
        assert!(refused("<extensions/>").phrase().contains("extensions"));
    }

    #[test]
    fn unsupported_conditions_are_each_refused_with_a_reason() {
        for (condition, expected) in [
            (
                "<cp:identity><cp:one id=\"sip:a@example.test\"/></cp:identity>",
                Unsupported::IdentityCondition,
            ),
            ("<anonymous/>", Unsupported::AnonymousCondition),
            ("<other-identity/>", Unsupported::AnonymousCondition),
            (
                "<cp:validity><cp:from>2026-01-01T00:00:00Z</cp:from><cp:until>2026-01-02T00:00:00Z</cp:until></cp:validity>",
                Unsupported::ValidityCondition,
            ),
            (
                "<presence-status><activity>busy</activity></presence-status>",
                Unsupported::PresenceCondition,
            ),
            ("<roaming/>", Unsupported::RoamingCondition),
            (
                "<cp:sphere>work</cp:sphere>",
                Unsupported::Condition("sphere".to_owned()),
            ),
        ] {
            let body = diversion(&rule("r", condition, "tel:+15550100"));
            assert_eq!(refused(&body), expected, "{condition}");
            // Positive control: the same rule with a supported condition maps.
            assert!(map(&diversion(&rule("r", "<busy/>", "tel:+15550100"))).is_ok());
        }
        assert!(
            refused(&diversion(&rule("r", "<roaming/>", "tel:+15550100")))
                .phrase()
                .contains("roaming")
        );
    }

    #[test]
    fn media_other_than_audio_and_combinations_are_refused() {
        assert_eq!(
            refused(&diversion(&rule(
                "r",
                "<media>video</media>",
                "tel:+15550100"
            ))),
            Unsupported::NonAudioMedia
        );
        assert_eq!(
            refused(&diversion(&rule(
                "r",
                "<media>audio</media><media>audio</media>",
                "tel:+15550100"
            ))),
            Unsupported::MultipleMedia
        );
        assert_eq!(
            refused(&diversion(&rule(
                "r",
                "<busy/><no-answer/>",
                "tel:+15550100"
            ))),
            Unsupported::CombinedConditions
        );
        // Positive control.
        assert!(
            map(&diversion(&rule(
                "r",
                "<busy/><media>audio</media>",
                "tel:+15550100"
            )))
            .is_ok()
        );
    }

    #[test]
    fn more_than_one_rule_for_one_condition_is_refused() {
        for condition in ["", "<busy/>", "<no-answer/>"] {
            let body = diversion(&format!(
                "{}{}",
                rule("one", condition, "tel:+15550100"),
                rule("two", condition, "tel:+15550101")
            ));
            assert!(
                matches!(refused(&body), Unsupported::DuplicateRule(_)),
                "{condition}"
            );
        }
        let distinct = diversion(&format!(
            "{}{}{}",
            rule("a", "", "tel:+15550100"),
            rule("b", "<busy/>", "tel:+15550101"),
            rule("c", "<no-answer/>", "tel:+15550102")
        ));
        assert_eq!(
            map(&distinct).unwrap().communication_diversion.rules.len(),
            3
        );
        assert!(
            constraint_phrase(&diversion(&format!(
                "{}{}",
                rule("same", "<busy/>", "tel:+15550100"),
                rule("same", "<no-answer/>", "tel:+15550100")
            )))
            .contains("unique")
        );
    }

    #[test]
    fn actions_other_than_forward_to_and_unknown_elements_are_refused() {
        let reject =
            r#"<cp:rule id="r"><cp:conditions/><cp:actions><reject/></cp:actions></cp:rule>"#;
        assert_eq!(
            refused(&diversion(reject)),
            Unsupported::Action("reject".to_owned())
        );
        let extra = r#"<cp:rule id="r"><cp:conditions/><cp:actions><forward-to><target>tel:+15550100</target><extra/></forward-to></cp:actions></cp:rule>"#;
        assert!(matches!(
            refused(&diversion(extra)),
            Unsupported::Element { .. }
        ));
        let attribute = r#"<communication-diversion mystery="1"/>"#;
        assert!(matches!(refused(attribute), Unsupported::Attribute { .. }));
    }

    #[test]
    fn a_target_must_look_like_a_target_and_is_kept_verbatim_when_it_does() {
        for good in [
            "tel:+15550100",
            "sip:+15550100@pbx.example.test;user=phone",
            "sips:201@pbx.example.test",
            "0201",
            "+15550100",
            "*72",
        ] {
            let model = map(&diversion(&rule("r", "<busy/>", good))).unwrap();
            assert_eq!(model.communication_diversion.rules[0].target, good);
        }
        for bad in [
            "",
            "tel:",
            "sip:",
            "hello",
            "tel:+1555 0100",
            "http://example.test",
            "ab12",
        ] {
            let body = diversion(&rule("r", "<busy/>", bad));
            assert!(
                matches!(map(&body), Err(MapError::Constraint(_))),
                "{bad:?}: {:?}",
                map(&body)
            );
        }
        let long = format!("sip:{}@example.test", "a".repeat(300));
        assert!(matches!(
            map(&diversion(&rule("r", "<busy/>", &long))),
            Err(MapError::Constraint(_))
        ));
    }

    #[test]
    fn a_rule_id_must_be_an_xml_name_because_the_schema_makes_it_an_id() {
        for good in ["rule1", "_x", "cfu-1", "a.b", "Régle"] {
            assert!(
                map(&diversion(&rule(good, "<busy/>", "tel:+15550100"))).is_ok(),
                "{good}"
            );
        }
        for bad in ["1rule", "a b", "a:b", "-x", "a&amp;b", "a&lt;b"] {
            let phrase = constraint_phrase(&diversion(&rule(bad, "<busy/>", "tel:+15550100")));
            assert!(phrase.contains("rule id"), "{bad}: {phrase}");
        }
        // A model built in code is held to it as well.
        let mut model = CommunicationDiversion::default();
        model.rules.push(DiversionRule {
            identifier: "not valid".to_owned(),
            condition: DiversionCondition::Busy,
            deactivated: false,
            audio_only: false,
            target: "tel:+15550100".to_owned(),
        });
        assert!(matches!(model.validate(), Err(MapError::Constraint(_))));
        model.rules[0].identifier = "valid".to_owned();
        assert!(model.validate().is_ok());
    }

    #[test]
    fn a_rule_needs_an_id_and_an_action_and_a_service_appears_once() {
        let no_id = r#"<cp:rule><cp:conditions/><cp:actions><forward-to><target>tel:+15550100</target></forward-to></cp:actions></cp:rule>"#;
        assert!(constraint_phrase(&diversion(no_id)).contains("id"));
        let no_actions = r#"<cp:rule id="r"><cp:conditions/></cp:rule>"#;
        assert!(constraint_phrase(&diversion(no_actions)).contains("actions"));
        let no_forward = r#"<cp:rule id="r"><cp:conditions/><cp:actions/></cp:rule>"#;
        assert!(constraint_phrase(&diversion(no_forward)).contains("forward-to"));
        let twice = "<communication-diversion/><communication-diversion/>";
        assert!(constraint_phrase(twice).contains("more than once"));
    }

    #[test]
    fn the_root_must_be_simservs_in_its_namespace() {
        for document in [
            "<simservs/>",
            r#"<other xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap"/>"#,
        ] {
            let tree = Element::parse(document.as_bytes()).unwrap();
            assert!(
                matches!(Simservs::from_tree(&tree), Err(MapError::Schema(_))),
                "{document}"
            );
        }
        let text = format!("{HEAD}stray<communication-diversion/></simservs>");
        let tree = Element::parse(text.as_bytes()).unwrap();
        assert!(matches!(
            Simservs::from_tree(&tree),
            Err(MapError::Schema(_))
        ));
    }

    #[test]
    fn to_tree_then_from_tree_returns_the_model_for_every_condition_and_flag() {
        let model = Simservs {
            communication_diversion: CommunicationDiversion {
                active: false,
                no_reply_timer_seconds: 180,
                rules: vec![
                    DiversionRule {
                        identifier: "u".into(),
                        condition: DiversionCondition::Unconditional,
                        deactivated: true,
                        audio_only: false,
                        target: "tel:+15550100".into(),
                    },
                    DiversionRule {
                        identifier: "b".into(),
                        condition: DiversionCondition::Busy,
                        deactivated: false,
                        audio_only: true,
                        target: "0101".into(),
                    },
                    DiversionRule {
                        identifier: "n".into(),
                        condition: DiversionCondition::NoAnswer,
                        deactivated: false,
                        audio_only: false,
                        target: "sip:+15550102@pbx.example.test;user=phone".into(),
                    },
                    DiversionRule {
                        identifier: "r".into(),
                        condition: DiversionCondition::NotReachable,
                        deactivated: false,
                        audio_only: false,
                        target: "sip:+15550102@pbx.example.test;user=phone".into(),
                    },
                    DiversionRule {
                        identifier: "g".into(),
                        condition: DiversionCondition::NotRegistered,
                        deactivated: false,
                        audio_only: false,
                        target: "sip:+15550102@pbx.example.test;user=phone".into(),
                    },
                ],
            },
            identity_restriction: IdentityRestriction {
                active: true,
                default_behaviour: PresentationBehaviour::Restricted,
            },
            incoming_barring: IncomingBarring {
                active: false,
                reject_anonymous: Some(AnonymousRule {
                    identifier: "acr".into(),
                    deactivated: true,
                }),
            },
        };
        let back = Simservs::from_tree(&model.to_tree()).unwrap();
        // The rules come back in condition order, which is the order they are written.
        assert_eq!(back, model);
    }
}
