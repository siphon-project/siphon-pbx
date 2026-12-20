//! Where an organisation's voice bot may hand a caller on: its transfer destinations, whether it may also send
//! a caller to any number, and the operator's say over that.
//!
//! **A destination is a name a model chooses, and a target the model never sees.** The name and the
//! description are what a bot is told ([`TransferBrief`]); the target is where the PBX takes the call when the
//! bot asks for the name, and it stays here. So a bot cannot be talked into naming a target, because it never
//! holds one: the most it can do is name a destination the organisation listed, in a mode the destination
//! allows.
//!
//! **One organisation's list never reaches another's call.** A brief is read for the call's own organisation
//! ([`for_brief`]), and that is the only read a call makes. The operator's bot serves every organisation, which
//! is why the list belongs to the organisation rather than to the bot.
//!
//! **Every target is checked against the organisation's own directory on every write** ([`check`]): an
//! extension and a ring's members must be the organisation's extensions, a queue its queue, and a number a
//! number a phone could dial. Deleting an extension or a queue a destination names is refused while it does
//! (`references::users_of`), and removing a destination a flow's voice block names is refused here, so a
//! target does not go stale behind the list.
//!
//! **Any number is the organisation's choice and the operator's to forbid.** The organisation turns
//! `allow_any_number` on; the operator can forbid it for every organisation ([`set_policy`]). While it is
//! forbidden an organisation cannot turn it on, and one that had it on is told it is off ([`for_brief`]), as an
//! organisation's own bots are simply not used while the operator lets organisations use only its own.

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::directory::OwnedNumbers;
use siphon_pbx_flow::hold::HoldAudio;
use siphon_pbx_flow::ids::{ExtensionId, PromptId, QueueId, TransferDestinationName};
use siphon_pbx_flow::model::Reference;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor, Author};
use crate::db::Database;
use crate::error::{Error, Result, parse_stored, to_stored};
use crate::operators::SessionOperator;
use crate::{TenantId, is_uuid, references};

/// The most destinations one organisation may list. A bot is told every one of them on every call, so this
/// also bounds what a brief carries.
pub const MAX_DESTINATIONS: usize = 50;

/// The longest name, in characters. The database holds the same limit.
pub const MAX_NAME_CHARS: usize = 64;

/// The longest description, in characters. The database holds the same limit.
pub const MAX_DESCRIPTION_CHARS: usize = 500;

/// The most extensions one ring may name.
pub const MAX_RING_MEMBERS: usize = 32;

/// How a bot may hand a caller to a destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    /// The PBX rings the destination while the caller stays with the bot, and joins them when it answers.
    Cold,
    /// The bot speaks to the destination first, and the caller is joined only if the destination accepts.
    Warm,
    /// The caller's own side is asked to place the call itself (a SIP REFER).
    Refer,
}

impl TransferMode {
    /// Every mode, in the order a list of them is kept and told in.
    pub const ALL: [Self; 3] = [Self::Cold, Self::Warm, Self::Refer];

    /// The name stored and sent.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cold => "cold",
            Self::Warm => "warm",
            Self::Refer => "refer",
        }
    }

    fn from_stored(stored: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|mode| mode.as_str() == stored)
            .ok_or_else(|| Error::Corrupt {
                what: "transfer destination",
                reason: format!("{stored:?} is not a transfer mode this release knows"),
            })
    }
}

/// Where a destination takes the call. The PBX's alone: never in a brief.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferTarget {
    /// One of the organisation's extensions.
    Extension(ExtensionId),
    /// A number outside, digits with an optional leading `+`, placed through the organisation's outbound flow
    /// as a phone's call out would be.
    Number(String),
    /// Several of the organisation's extensions, rung together.
    RingGroup(Vec<ExtensionId>),
    /// One of the organisation's queues.
    Queue(QueueId),
}

/// The caller ID a transfer to a number presents to the party it rings, in place of whatever the organisation's
/// outbound flow would present. It rides on the one mechanism a call out already has
/// (`siphon_pbx_flow::model::CallerId`): the `From` and `P-Asserted-Identity` the leg carries, and `Privacy: id`
/// (RFC 3323, RFC 3325) where it is withheld.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferCallerId {
    /// The original caller's own number. A caller who withheld theirs stays withheld.
    Caller {},
    /// One of the organisation's own numbers, which is checked when it is written and again when a call uses it.
    Number { number: String },
    /// Presented as anonymous (RFC 3323).
    Withheld {},
}

/// One destination as an administrator writes it and reads it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferDestination {
    /// What the bot names to choose it: lowercase letters, digits, `-` and `_`, unique within the
    /// organisation.
    pub name: TransferDestinationName,
    /// What the bot is told the destination is for.
    pub description: String,
    pub target: TransferTarget,
    /// The ways it may be reached, at least one.
    pub modes: Vec<TransferMode>,
    /// What the party rung sees as the caller, for a destination that is a number reached cold or warm (a warm
    /// transfer's consult call). Absent is what it always was: whatever the outbound flow presents. A refer
    /// is placed by the caller's own side, which the PBX cannot speak for, so it is ignored there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_id: Option<TransferCallerId>,
    /// For a queue destination: the key a caller presses while waiting to leave the queue and go back to the
    /// bot that placed them there. One of `0`-`9`, `*` and `#`. Absent is no way out: the caller waits for an
    /// agent or for the queue's own failover. Refused on any other kind of target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakout_key: Option<char>,
}

/// An organisation's transfer settings, as written: the whole list, whether any number is allowed, and what a
/// caller hears while the bot consults a destination.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferSettings {
    pub destinations: Vec<TransferDestination>,
    #[serde(default)]
    pub allow_any_number: bool,
    /// The organisation's prompt played to the caller, in a loop, while its bot consults a destination before
    /// connecting them (a warm transfer). `None` leaves the caller waiting in silence. Left out of a write,
    /// it is unset, as every other field of this whole-settings write is.
    #[serde(default)]
    pub hold_prompt: Option<PromptId>,
    /// With no `hold_prompt`, the caller hears nothing instead of the regional ringback tone. Ignored while a
    /// prompt is set, which always wins. Left out of a write, it is off.
    #[serde(default)]
    pub silent_hold: bool,
}

/// An organisation's transfer settings, as read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TransferSettingsView {
    /// In the order they were listed, which is the order a bot is told them in.
    pub destinations: Vec<TransferDestination>,
    /// What the organisation chose.
    pub allow_any_number: bool,
    /// Whether the operator lets organisations allow any number. While it is false, `allow_any_number` is
    /// treated as off whatever it says, and cannot be turned on.
    pub any_number_permitted: bool,
    /// The prompt a caller hears while the bot consults a destination; `None` is the regional ringback tone,
    /// or silence where `silent_hold` is on.
    pub hold_prompt: Option<PromptId>,
    /// Whether an organisation with no `hold_prompt` has the caller wait in silence.
    pub silent_hold: bool,
}

/// What a call reads when its bot asks for a transfer: the organisation's destinations, targets and all,
/// whether any number is allowed (off while the operator forbids it), and what a warm one holds the caller
/// with, already resolved from the hold prompt, the silent-hold choice and the dialling plan's country.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForATransfer {
    pub destinations: Vec<TransferDestination>,
    pub any_number: bool,
    pub hold: HoldAudio,
}

/// One destination as a bot is told it: no target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BriefDestination {
    pub name: TransferDestinationName,
    pub description: String,
    pub modes: Vec<TransferMode>,
}

/// What a bot is told about where it may hand the caller on: the call's own organisation's destinations, and
/// whether it may name any number.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TransferBrief {
    pub destinations: Vec<BriefDestination>,
    /// The organisation allows any number and the operator does not forbid it.
    pub any_number: bool,
}

impl TransferBrief {
    /// Only the destinations `subset` names, in the organisation's order; every one of them for `None`. A name
    /// the organisation no longer lists names nothing, so it is simply not there. `any_number` is not the
    /// block's to narrow: it is the organisation's setting, and a number is checked against the outbound flow
    /// whoever asks.
    pub fn narrowed(self, subset: Option<&[TransferDestinationName]>) -> Self {
        match subset {
            None => self,
            Some(names) => Self {
                destinations: self
                    .destinations
                    .into_iter()
                    .filter(|destination| names.contains(&destination.name))
                    .collect(),
                any_number: self.any_number,
            },
        }
    }
}

/// The operator's policy, deployment-wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferPolicy {
    /// Whether organisations may let their voice bot send a caller to any number.
    pub organisations_may_allow_any_number: bool,
}

/// What an organisation's directory holds that a target may name: its extensions and its queues.
#[derive(Debug, Clone, Default)]
pub struct Targets {
    pub extensions: HashSet<String>,
    pub queues: HashSet<String>,
    /// The organisation's own numbers, which a destination's caller ID may name.
    pub numbers: OwnedNumbers,
}

fn check_name(name: &TransferDestinationName) -> Result<()> {
    let text = name.as_str();
    let mut characters = text.chars();
    let well_formed = characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && characters.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '-'
                || character == '_'
        })
        && text.chars().count() <= MAX_NAME_CHARS;
    if well_formed {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "a transfer destination's name is 1 to {MAX_NAME_CHARS} lowercase letters, digits, - and _, \
             starting with a letter or a digit: {text:?} is not"
        )))
    }
}

fn check_description(name: &TransferDestinationName, description: &str) -> Result<String> {
    let trimmed = description.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(format!(
            "transfer destination {name} needs a description: it is what the bot is told the destination is for"
        )));
    }
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(Error::Invalid(format!(
            "transfer destination {name}'s description may have at most {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::Invalid(format!(
            "transfer destination {name}'s description is one line of text"
        )));
    }
    Ok(trimmed.to_owned())
}

fn check_modes(
    name: &TransferDestinationName,
    modes: &[TransferMode],
) -> Result<Vec<TransferMode>> {
    let set: BTreeSet<TransferMode> = modes.iter().copied().collect();
    if set.is_empty() {
        return Err(Error::Invalid(format!(
            "transfer destination {name} needs at least one mode (cold, warm or refer)"
        )));
    }
    if set.len() != modes.len() {
        return Err(Error::Invalid(format!(
            "transfer destination {name} names a mode twice"
        )));
    }
    Ok(set.into_iter().collect())
}

fn check_target(
    name: &TransferDestinationName,
    target: &TransferTarget,
    targets: &Targets,
) -> Result<()> {
    let extension = |extension: &ExtensionId| {
        if targets.extensions.contains(extension.as_str()) {
            Ok(())
        } else {
            Err(Error::Invalid(format!(
                "transfer destination {name} names extension {extension}, which this organisation does not have"
            )))
        }
    };
    match target {
        TransferTarget::Extension(target) => extension(target),
        TransferTarget::Number(number) => {
            if siphon_pbx_flow::validate::is_dialable(number) {
                Ok(())
            } else {
                Err(Error::Invalid(format!(
                    "transfer destination {name}'s number {number:?} is not a number: digits, with an optional leading +"
                )))
            }
        }
        TransferTarget::RingGroup(members) => {
            if members.is_empty() || members.len() > MAX_RING_MEMBERS {
                return Err(Error::Invalid(format!(
                    "transfer destination {name}'s ring group names 1 to {MAX_RING_MEMBERS} extensions"
                )));
            }
            let distinct: HashSet<&ExtensionId> = members.iter().collect();
            if distinct.len() != members.len() {
                return Err(Error::Invalid(format!(
                    "transfer destination {name}'s ring group names an extension twice"
                )));
            }
            members.iter().try_for_each(extension)
        }
        TransferTarget::Queue(queue) => {
            if targets.queues.contains(queue.as_str()) {
                Ok(())
            } else {
                Err(Error::Invalid(format!(
                    "transfer destination {name} names queue {queue}, which this organisation does not have"
                )))
            }
        }
    }
}

/// The destination's caller ID as it is kept, or why it is refused: only a number can present one (an
/// extension, a ring and a queue are internal), not one reached only by a refer (the caller's own side places
/// that call), and a number it names must be one of the organisation's own.
fn check_caller_id(
    destination: &TransferDestination,
    targets: &Targets,
) -> Result<Option<TransferCallerId>> {
    let name = &destination.name;
    let Some(caller_id) = &destination.caller_id else {
        return Ok(None);
    };
    if !matches!(destination.target, TransferTarget::Number(_)) {
        return Err(Error::Invalid(format!(
            "transfer destination {name} is not a number, and a caller ID is presented only to a number: an \
             extension, ring group or queue is internal and shows the caller as it always has"
        )));
    }
    if destination.modes == [TransferMode::Refer] {
        return Err(Error::Invalid(format!(
            "transfer destination {name} is reached only by refer, which the caller's own side places, so the \
             PBX cannot choose what it presents: list cold or warm too, or leave the caller ID out"
        )));
    }
    match caller_id {
        TransferCallerId::Caller {} | TransferCallerId::Withheld {} => Ok(Some(caller_id.clone())),
        TransferCallerId::Number { number } => {
            let number = number.trim();
            if !siphon_pbx_flow::validate::is_dialable(number) {
                return Err(Error::Invalid(format!(
                    "transfer destination {name}'s caller ID {number:?} is not a number: digits, with an \
                     optional leading +"
                )));
            }
            if targets.numbers.owns(number) != Some(true) {
                return Err(Error::Invalid(format!(
                    "transfer destination {name}'s caller ID {number:?} is not one of this organisation's own \
                     numbers: a transfer presents only a number the organisation owns"
                )));
            }
            Ok(Some(TransferCallerId::Number {
                number: number.to_owned(),
            }))
        }
    }
}

/// A queue destination's breakout key, when it has one: a key a phone has, on a queue and nothing else. A key on
/// a destination that is not a queue has nothing to leave, so it is refused rather than kept and ignored.
fn check_breakout_key(destination: &TransferDestination) -> Result<Option<char>> {
    let Some(key) = destination.breakout_key else {
        return Ok(None);
    };
    if !matches!(destination.target, TransferTarget::Queue(_)) {
        return Err(Error::Invalid(format!(
            "transfer destination {} sets a breakout_key, which only a queue destination has: a caller leaves a              queue by it",
            destination.name
        )));
    }
    if !key.is_ascii_digit() && key != '*' && key != '#' {
        return Err(Error::Invalid(format!(
            "transfer destination {}'s breakout_key {key:?} is not a key a phone has: use one of 0-9, * and #",
            destination.name
        )));
    }
    Ok(Some(key))
}

/// `settings`' destinations as they are kept, or why they are refused: each name well formed and unique, each
/// description one line, each mode list a set, every target one of `targets`' or a dialable number, and every
/// caller ID one a number destination may present.
pub fn check(settings: &TransferSettings, targets: &Targets) -> Result<Vec<TransferDestination>> {
    if settings.destinations.len() > MAX_DESTINATIONS {
        return Err(Error::Invalid(format!(
            "an organisation may have at most {MAX_DESTINATIONS} transfer destinations"
        )));
    }
    let mut seen = HashSet::new();
    let mut checked = Vec::with_capacity(settings.destinations.len());
    for destination in &settings.destinations {
        check_name(&destination.name)?;
        if !seen.insert(destination.name.clone()) {
            return Err(Error::Invalid(format!(
                "transfer destination {} is listed twice: a name is what the bot chooses, so it is unique",
                destination.name
            )));
        }
        let description = check_description(&destination.name, &destination.description)?;
        let modes = check_modes(&destination.name, &destination.modes)?;
        check_target(&destination.name, &destination.target, targets)?;
        // A warm transfer is the bot talking to one person before it connects the caller, and a ring of
        // several has no one person: whichever phone answered first would be asked on behalf of all of them.
        // Refused here, so a brief never offers what the call would then refuse.
        if matches!(destination.target, TransferTarget::RingGroup(_))
            && modes.contains(&TransferMode::Warm)
        {
            return Err(Error::Invalid(format!(
                "transfer destination {} rings several extensions, and a warm transfer consults one person: \
                 point it at one extension or a number, or leave warm off",
                destination.name
            )));
        }
        // A queue takes the caller cold: the bot is not on the line to consult anybody, and a REFER names one
        // address where a queue has none.
        if matches!(destination.target, TransferTarget::Queue(_)) && modes != [TransferMode::Cold] {
            return Err(Error::Invalid(format!(
                "transfer destination {} is a queue, and a queue is reached by a cold transfer only: list cold \
                 and nothing else",
                destination.name
            )));
        }
        let caller_id = check_caller_id(destination, targets)?;
        let breakout_key = check_breakout_key(destination)?;
        checked.push(TransferDestination {
            name: destination.name.clone(),
            description,
            target: destination.target.clone(),
            modes,
            caller_id,
            breakout_key,
        });
    }
    Ok(checked)
}

/// Whether `target` names `reference`: what keeps an extension or a queue a destination leads to from being
/// deleted under it.
pub fn target_names(target: &TransferTarget, reference: &Reference<'_>) -> bool {
    match (target, reference) {
        (TransferTarget::Extension(extension), Reference::Extension(named)) => extension == *named,
        (TransferTarget::RingGroup(members), Reference::Extension(named)) => {
            members.iter().any(|member| member == *named)
        }
        (TransferTarget::Queue(queue), Reference::Queue(named)) => queue == *named,
        _ => false,
    }
}

const COLUMNS: &str = "name, description, target::text, modes, caller_id::text, breakout_key";

fn from_row(row: &tokio_postgres::Row) -> Result<TransferDestination> {
    let modes: Vec<String> = row.get(3);
    Ok(TransferDestination {
        name: TransferDestinationName::new(row.get::<_, String>(0)),
        description: row.get(1),
        target: parse_stored("transfer destination", row.get(2))?,
        modes: modes
            .iter()
            .map(|mode| TransferMode::from_stored(mode))
            .collect::<Result<_>>()?,
        caller_id: row
            .get::<_, Option<String>>(4)
            .map(|stored| parse_stored("transfer destination caller id", &stored))
            .transpose()?,
        breakout_key: row
            .get::<_, Option<String>>(5)
            .map(|stored| parse_breakout_key(&stored))
            .transpose()?,
    })
}

/// A stored breakout key: exactly one character, as the write keeps it.
fn parse_breakout_key(stored: &str) -> Result<char> {
    let mut characters = stored.chars();
    match (characters.next(), characters.next()) {
        (Some(key), None) => Ok(key),
        _ => Err(Error::Corrupt {
            what: "transfer destination breakout key",
            reason: format!("{stored:?} is not one character"),
        }),
    }
}

/// The organisation's destinations, in the order they were listed.
pub async fn destinations(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Vec<TransferDestination>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let rows = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM transfer_destinations
                 WHERE tenant_id = $1::text::uuid ORDER BY position"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

async fn policy_of(client: &impl GenericClient, lock: bool) -> Result<TransferPolicy> {
    let sql = if lock {
        "SELECT organisations_may_allow_any_number FROM deployment_transfer_policy FOR SHARE"
    } else {
        "SELECT organisations_may_allow_any_number FROM deployment_transfer_policy"
    };
    // The migration writes the one row; a database without it is read as the default, allowed.
    let allowed = client
        .query_opt(sql, &[])
        .await?
        .is_none_or(|row| row.get::<_, bool>(0));
    Ok(TransferPolicy {
        organisations_may_allow_any_number: allowed,
    })
}

/// The operator's policy.
pub async fn policy(database: &Database) -> Result<TransferPolicy> {
    let connection = database.get().await?;
    policy_of(&*connection, false).await
}

/// Set the operator's policy, recorded in the deployment's audit log when it changes. Organisations that had
/// any number on keep it stored and are treated as off while it is forbidden.
pub async fn set_policy(
    database: &Database,
    by: &SessionOperator,
    policy: TransferPolicy,
) -> Result<TransferPolicy> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let before = transaction
        .query_opt(
            "SELECT organisations_may_allow_any_number FROM deployment_transfer_policy FOR UPDATE",
            &[],
        )
        .await?
        .map(|row| row.get::<_, bool>(0));
    transaction
        .execute(
            "INSERT INTO deployment_transfer_policy (singleton, organisations_may_allow_any_number)
             VALUES (true, $1)
             ON CONFLICT (singleton) DO UPDATE
               SET organisations_may_allow_any_number = EXCLUDED.organisations_may_allow_any_number,
                   updated_at = now()",
            &[&policy.organisations_may_allow_any_number],
        )
        .await?;
    if before != Some(policy.organisations_may_allow_any_number) {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "transfer_policy.organisations_may_allow_any_number",
            if policy.organisations_may_allow_any_number {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(policy)
}

/// The organisation's own choices on `tenants`: whether any number is allowed, its hold prompt, and whether
/// it chose silence over the ringback tone.
async fn chosen(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<(bool, Option<PromptId>, bool)> {
    let row = client
        .query_opt(
            "SELECT allow_any_number, transfer_hold_prompt::text, transfer_silent_hold
             FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    Ok((
        row.get(0),
        row.get::<_, Option<String>>(1).map(PromptId::from),
        row.get(2),
    ))
}

async fn view(client: &impl GenericClient, tenant: &TenantId) -> Result<TransferSettingsView> {
    let (allow_any_number, hold_prompt, silent_hold) = chosen(client, tenant).await?;
    Ok(TransferSettingsView {
        destinations: destinations(client, tenant).await?,
        allow_any_number,
        any_number_permitted: policy_of(client, false)
            .await?
            .organisations_may_allow_any_number,
        hold_prompt,
        silent_hold,
    })
}

/// The organisation's transfer settings. 404 for an organisation that does not exist, rather than an empty
/// list that reads as "none set".
pub async fn get(database: &Database, tenant: &TenantId) -> Result<TransferSettingsView> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    view(&*connection, tenant).await
}

async fn targets_of(client: &impl GenericClient, tenant: &TenantId) -> Result<Targets> {
    let extensions = client
        .query(
            "SELECT number FROM extensions WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    let queues = client
        .query(
            "SELECT id::text FROM queues WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    let numbers = crate::numbers::owned(client, tenant).await?;
    Ok(Targets {
        extensions,
        queues,
        numbers,
    })
}

/// A one-line account of the settings for the audit log: every name with its modes, and any number. Never a
/// target's number: the log says what changed, and the settings page says where each one leads.
fn summary(
    destinations: &[TransferDestination],
    allow_any_number: bool,
    hold_prompt: Option<&PromptId>,
    silent_hold: bool,
) -> String {
    let listed = if destinations.is_empty() {
        "no destinations".to_owned()
    } else {
        destinations
            .iter()
            .map(|destination| {
                format!(
                    "{} ({}{}{})",
                    destination.name,
                    destination
                        .modes
                        .iter()
                        .map(|mode| mode.as_str())
                        .collect::<Vec<_>>()
                        .join("/"),
                    match destination.caller_id {
                        None => "",
                        Some(TransferCallerId::Caller {}) => "; caller id caller",
                        Some(TransferCallerId::Number { .. }) => "; caller id number",
                        Some(TransferCallerId::Withheld {}) => "; caller id withheld",
                    },
                    if destination.breakout_key.is_some() {
                        "; breakout key"
                    } else {
                        ""
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "{listed}; any number {}; hold prompt {}; silent hold {}",
        if allow_any_number { "on" } else { "off" },
        hold_prompt.map_or("none", PromptId::as_str),
        if silent_hold { "on" } else { "off" }
    )
}

/// Replace the organisation's transfer settings with `settings`, recorded in its own audit log as `by`.
///
/// Refused, with nothing changed, when a destination does not pass [`check`] against the organisation's own
/// extensions and queues; when it turns any number on while the operator forbids it
/// ([`Error::AnyNumberNotAllowed`]); and when it drops a destination one of the organisation's flows still
/// names in a voice block.
pub async fn replace(
    database: &Database,
    by: impl Into<Author<'_>>,
    tenant: &TenantId,
    settings: &TransferSettings,
) -> Result<TransferSettingsView> {
    let by: Author<'_> = by.into();
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The organisation's lock, so two writes are decided one after the other, each against what the other
    // left; and the operator's policy held as read, so it cannot be turned off between this check and commit.
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let policy = policy_of(&transaction, true).await?;
    if settings.allow_any_number && !policy.organisations_may_allow_any_number {
        return Err(Error::AnyNumberNotAllowed);
    }
    let targets = targets_of(&transaction, tenant).await?;
    let checked = check(settings, &targets)?;
    // The organisation's own prompt, or nothing: named by the pair, so another organisation's prompt reads
    // as one that does not exist, and the key on `tenants` refuses it again if this were ever skipped.
    if let Some(prompt) = &settings.hold_prompt {
        let ours = is_uuid(prompt.as_str())
            && transaction
                .query_opt(
                    "SELECT 1 FROM prompts WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                    &[&tenant.as_str(), &prompt.as_str()],
                )
                .await?
                .is_some();
        if !ours {
            return Err(Error::Invalid(format!(
                "the hold prompt names prompt {prompt}, which this organisation does not have"
            )));
        }
    }
    let kept: HashSet<&TransferDestinationName> = checked
        .iter()
        .map(|destination| &destination.name)
        .collect();
    for held in destinations(&transaction, tenant).await? {
        if kept.contains(&held.name) {
            continue;
        }
        let users = references::users_of(
            &transaction,
            tenant,
            Reference::TransferDestination(&held.name),
        )
        .await?;
        if !users.is_empty() {
            return Err(Error::Conflict(format!(
                "transfer destination {} is still named by {}",
                held.name,
                users.join(", ")
            )));
        }
    }
    transaction
        .execute(
            "DELETE FROM transfer_destinations WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    for (position, destination) in checked.iter().enumerate() {
        let position = i32::try_from(position).map_err(|_| {
            Error::Invalid(format!(
                "an organisation may have at most {MAX_DESTINATIONS} transfer destinations"
            ))
        })?;
        let target =
            serde_json::to_string(&destination.target).map_err(|error| Error::Corrupt {
                what: "transfer destination",
                reason: error.to_string(),
            })?;
        let caller_id = destination
            .caller_id
            .as_ref()
            .map(|caller_id| to_stored("transfer destination caller id", caller_id))
            .transpose()?;
        let breakout_key = destination.breakout_key.map(|key| key.to_string());
        let modes: Vec<&str> = destination.modes.iter().map(|mode| mode.as_str()).collect();
        transaction
            .execute(
                "INSERT INTO transfer_destinations
                     (tenant_id, name, description, target, modes, position, caller_id, breakout_key)
                 VALUES ($1::text::uuid, $2, $3, $4::text::jsonb, $5, $6, $7::text::jsonb, $8)",
                &[
                    &tenant.as_str(),
                    &destination.name.as_str(),
                    &destination.description,
                    &target,
                    &modes,
                    &position,
                    &caller_id,
                    &breakout_key,
                ],
            )
            .await?;
    }
    transaction
        .execute(
            "UPDATE tenants SET allow_any_number = $2, transfer_hold_prompt = $3::text::uuid,
                    transfer_silent_hold = $4
             WHERE id = $1::text::uuid",
            &[
                &tenant.as_str(),
                &settings.allow_any_number,
                &settings.hold_prompt.as_ref().map(PromptId::as_str),
                &settings.silent_hold,
            ],
        )
        .await?;
    by.record(
        &transaction,
        tenant,
        "transfer-destinations.replaced",
        &summary(
            &checked,
            settings.allow_any_number,
            settings.hold_prompt.as_ref(),
            settings.silent_hold,
        ),
    )
    .await?;
    let written = view(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(written)
}

/// What a voice bot on a call of `tenant` is told: the organisation's destinations without their targets, and
/// whether it may name any number, which is off while the operator forbids it whatever the organisation chose.
pub async fn for_brief(client: &impl GenericClient, tenant: &TenantId) -> Result<TransferBrief> {
    let listed = destinations(client, tenant).await?;
    let chosen: bool = client
        .query_opt(
            "SELECT allow_any_number FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let permitted = policy_of(client, false)
        .await?
        .organisations_may_allow_any_number;
    Ok(brief_of(listed, chosen && permitted))
}

/// The brief for `listed`: each destination with every mode it lists, warm included, and without its
/// target. Every mode a destination may be written with is one a call carries out (a warm transfer to a ring
/// of several is refused at the write, [`check`]), so nothing is offered that the call then refuses.
fn brief_of(listed: Vec<TransferDestination>, any_number: bool) -> TransferBrief {
    TransferBrief {
        destinations: listed
            .into_iter()
            .map(|destination| BriefDestination {
                name: destination.name,
                description: destination.description,
                modes: destination.modes,
            })
            .collect(),
        any_number,
    }
}

/// What a call of `tenant` may be transferred to: the organisation's destinations, targets and all, whether
/// it may go to any number (off while the operator forbids it), and the hold prompt a warm transfer plays.
/// Read once per transfer a bot asks for, for the call's own organisation and no other.
pub async fn for_a_transfer(database: &Database, tenant: &TenantId) -> Result<ForATransfer> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let mut listed = destinations(&*connection, tenant).await?;
    // A number a destination presents is checked again here, where the call uses it: the organisation may have
    // given the number up since the destination was written.
    if listed
        .iter()
        .any(|destination| matches!(destination.caller_id, Some(TransferCallerId::Number { .. })))
    {
        let owned = crate::numbers::owned(&*connection, tenant).await?;
        for destination in &mut listed {
            presenting_only_what_is_owned(destination, tenant, &owned);
        }
    }
    let (allow_any_number, hold_prompt, silent_hold) = chosen(&*connection, tenant).await?;
    let permitted = policy_of(&*connection, false)
        .await?
        .organisations_may_allow_any_number;
    // The ringback is the country's own, which only the dialling plan knows; an organisation without one
    // gets the European tone. Not read at all when the prompt or silence settles it.
    let country_code = if hold_prompt.is_none() && !silent_hold {
        // A plan that cannot be read must not fail the transfer: the caller gets the European tone, and the
        // error is said so the plan can be put right.
        match crate::organisation::dialling_plan(database, tenant).await {
            Ok(plan) => plan.map(|plan| plan.country_code),
            Err(error) => {
                tracing::error!(
                    tenant = tenant.as_str(),
                    %error,
                    "the organisation's dialling plan could not be read for a warm transfer's hold; \
                     the caller is played the European ringback"
                );
                None
            }
        }
    } else {
        None
    };
    Ok(ForATransfer {
        destinations: listed,
        any_number: allow_any_number && permitted,
        hold: HoldAudio::resolve(hold_prompt, silent_hold, country_code.as_deref()),
    })
}

/// Drop a destination's caller ID when it names a number the organisation no longer owns, saying so: the transfer
/// is then placed as a destination without one always was (whatever the outbound flow presents), never with a
/// number that is not the organisation's to show.
fn presenting_only_what_is_owned(
    destination: &mut TransferDestination,
    tenant: &TenantId,
    owned: &OwnedNumbers,
) {
    let Some(TransferCallerId::Number { number }) = &destination.caller_id else {
        return;
    };
    if owned.owns(number) == Some(true) {
        return;
    }
    tracing::error!(
        organisation = tenant.as_str(),
        destination = destination.name.as_str(),
        number,
        "a transfer destination's caller ID is a number the organisation no longer owns; the transfer presents \
         what the outbound flow presents instead"
    );
    destination.caller_id = None;
}

/// The names of the organisation's destinations, for the directory a flow is validated against.
pub async fn names(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Vec<TransferDestinationName>> {
    Ok(destinations(client, tenant)
        .await?
        .into_iter()
        .map(|destination| destination.name)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets() -> Targets {
        Targets {
            extensions: ["201", "202", "203"].map(str::to_owned).into(),
            queues: ["11111111-1111-4111-8111-111111111111".to_owned()].into(),
            // The organisation owns +15550100 to +15550109.
            numbers: OwnedNumbers::new([(15550100, 15550109)]),
        }
    }

    fn destination(name: &str, target: TransferTarget) -> TransferDestination {
        TransferDestination {
            name: TransferDestinationName::new(name),
            description: "Questions about an order".to_owned(),
            target,
            modes: vec![TransferMode::Cold],
            caller_id: None,
            breakout_key: None,
        }
    }

    fn settings(destinations: Vec<TransferDestination>) -> TransferSettings {
        TransferSettings {
            destinations,
            allow_any_number: false,
            hold_prompt: None,
            silent_hold: false,
        }
    }

    #[test]
    fn a_brief_offers_warm_where_a_destination_lists_it_and_never_a_target() {
        let mut warm_and_cold = destination("support", TransferTarget::Extension("201".into()));
        warm_and_cold.modes = vec![TransferMode::Cold, TransferMode::Warm, TransferMode::Refer];
        let mut warm_only = destination("sales", TransferTarget::Number("+15550100".to_owned()));
        warm_only.modes = vec![TransferMode::Warm];
        let cold_only = destination("desk", TransferTarget::Extension("202".into()));
        let brief = brief_of(vec![warm_and_cold, warm_only, cold_only], false);
        assert_eq!(brief.destinations.len(), 3, "{brief:?}");
        assert_eq!(
            brief.destinations[0].modes,
            vec![TransferMode::Cold, TransferMode::Warm, TransferMode::Refer]
        );
        assert_eq!(brief.destinations[1].modes, vec![TransferMode::Warm]);
        // The control: a destination that does not list warm is not offered it.
        assert_eq!(brief.destinations[2].modes, vec![TransferMode::Cold]);
        let json = serde_json::to_string(&brief).expect("json");
        assert!(json.contains("\"warm\""), "{json}");
        assert!(
            !json.contains("+15550100") && !json.contains("201"),
            "{json}"
        );
    }

    #[test]
    fn a_warm_transfer_to_a_ring_of_several_is_refused_at_the_write() {
        let mut ring = destination(
            "desk",
            TransferTarget::RingGroup(vec!["202".into(), "203".into()]),
        );
        ring.modes = vec![TransferMode::Cold, TransferMode::Warm];
        let refused = check(&settings(vec![ring.clone()]), &targets()).expect_err("refused");
        assert!(
            refused.to_string().contains("consults one person"),
            "{refused}"
        );
        // The control: the same ring, cold only, is taken; and warm to one extension is too.
        ring.modes = vec![TransferMode::Cold];
        assert!(check(&settings(vec![ring]), &targets()).is_ok());
        let mut one = destination("support", TransferTarget::Extension("201".into()));
        one.modes = vec![TransferMode::Warm];
        assert!(check(&settings(vec![one]), &targets()).is_ok());
    }

    #[test]
    fn every_kind_of_target_the_organisation_has_is_taken() {
        let taken = check(
            &settings(vec![
                destination("support", TransferTarget::Extension("201".into())),
                destination("sales", TransferTarget::Number("+15550100".to_owned())),
                destination(
                    "desk",
                    TransferTarget::RingGroup(vec!["202".into(), "203".into()]),
                ),
                destination(
                    "queue_1",
                    TransferTarget::Queue("11111111-1111-4111-8111-111111111111".into()),
                ),
            ]),
            &targets(),
        )
        .expect("taken");
        assert_eq!(taken.len(), 4);
    }

    #[test]
    fn a_queue_destination_keeps_each_key_a_phone_has_as_its_breakout_key() {
        let queue = || TransferTarget::Queue("11111111-1111-4111-8111-111111111111".into());
        for key in "0123456789*#".chars() {
            let mut one = destination("line", queue());
            one.breakout_key = Some(key);
            let kept = check(&settings(vec![one]), &targets()).expect("a key a phone has");
            assert_eq!(kept[0].breakout_key, Some(key));
        }
        // The control: no key stays no key.
        let kept = check(&settings(vec![destination("line", queue())]), &targets()).expect("kept");
        assert_eq!(kept[0].breakout_key, None);
    }

    #[test]
    fn a_breakout_key_that_is_not_a_phone_key_is_refused_beside_a_good_one() {
        let queue = || TransferTarget::Queue("11111111-1111-4111-8111-111111111111".into());
        for key in ['a', 'A', ' ', '-', '+', '\u{0661}'] {
            let mut one = destination("line", queue());
            one.breakout_key = Some(key);
            let refused = check(&settings(vec![one]), &targets());
            assert!(matches!(refused, Err(Error::Invalid(_))), "{key:?}");
        }
        let mut good = destination("line", queue());
        good.breakout_key = Some('9');
        assert!(check(&settings(vec![good]), &targets()).is_ok());
    }

    #[test]
    fn a_breakout_key_is_refused_on_a_target_that_is_not_a_queue() {
        let mut number = destination("sales", TransferTarget::Number("+15550100".to_owned()));
        number.breakout_key = Some('9');
        let mut extension = destination("desk", TransferTarget::Extension("201".into()));
        extension.breakout_key = Some('9');
        for refused_one in [number, extension] {
            let name = refused_one.name.clone();
            let refused = check(&settings(vec![refused_one]), &targets());
            assert!(matches!(refused, Err(Error::Invalid(_))), "{name}");
        }
        // The control: the same destinations without a key are taken.
        let number = destination("sales", TransferTarget::Number("+15550100".to_owned()));
        assert!(check(&settings(vec![number]), &targets()).is_ok());
    }

    #[test]
    fn a_stored_breakout_key_is_one_character() {
        assert_eq!(parse_breakout_key("#").expect("one key"), '#');
        assert!(parse_breakout_key("").is_err());
        assert!(parse_breakout_key("12").is_err());
    }

    #[test]
    fn a_queue_destination_is_cold_only() {
        let queue = || TransferTarget::Queue("11111111-1111-4111-8111-111111111111".into());
        for modes in [
            vec![TransferMode::Warm],
            vec![TransferMode::Refer],
            vec![TransferMode::Cold, TransferMode::Warm],
            vec![TransferMode::Cold, TransferMode::Refer],
        ] {
            let mut one = destination("line", queue());
            one.modes = modes.clone();
            let refused = check(&settings(vec![one]), &targets());
            assert!(matches!(refused, Err(Error::Invalid(_))), "{modes:?}");
        }
        // The control: the same queue, cold only, is taken, and a number listing every mode still is.
        assert!(check(&settings(vec![destination("line", queue())]), &targets()).is_ok());
        let mut number = destination("sales", TransferTarget::Number("+15550100".to_owned()));
        number.modes = vec![TransferMode::Cold, TransferMode::Warm, TransferMode::Refer];
        assert!(check(&settings(vec![number]), &targets()).is_ok());
    }

    #[test]
    fn a_target_the_organisation_does_not_have_is_refused() {
        for target in [
            TransferTarget::Extension("999".into()),
            TransferTarget::RingGroup(vec!["201".into(), "999".into()]),
            TransferTarget::Queue("22222222-2222-4222-8222-222222222222".into()),
            TransferTarget::Number("not a number".to_owned()),
            TransferTarget::Number(String::new()),
            TransferTarget::RingGroup(Vec::new()),
            TransferTarget::RingGroup(vec!["201".into(), "201".into()]),
        ] {
            let refused = check(
                &settings(vec![destination("support", target.clone())]),
                &targets(),
            );
            assert!(matches!(refused, Err(Error::Invalid(_))), "{target:?}");
        }
        // The positive control: the same destination with a target the organisation has is taken.
        assert!(
            check(
                &settings(vec![destination(
                    "support",
                    TransferTarget::Extension("201".into())
                )]),
                &targets()
            )
            .is_ok()
        );
    }

    #[test]
    fn a_name_is_a_lowercase_slug_and_unique() {
        for refused in [
            "",
            "Support",
            "-support",
            "sup port",
            "support!",
            &"x".repeat(65),
        ] {
            let result = check(
                &settings(vec![destination(
                    refused,
                    TransferTarget::Extension("201".into()),
                )]),
                &targets(),
            );
            assert!(result.is_err(), "{refused:?}");
        }
        let twice = check(
            &settings(vec![
                destination("support", TransferTarget::Extension("201".into())),
                destination("support", TransferTarget::Extension("202".into())),
            ]),
            &targets(),
        );
        assert!(twice.is_err());
        for taken in ["support", "2nd-line", "after_hours", &"x".repeat(64)] {
            assert!(
                check(
                    &settings(vec![destination(
                        taken,
                        TransferTarget::Extension("201".into())
                    )]),
                    &targets()
                )
                .is_ok(),
                "{taken:?}"
            );
        }
    }

    #[test]
    fn modes_are_a_non_empty_set_kept_in_one_order() {
        let mut written = destination("support", TransferTarget::Extension("201".into()));
        written.modes = vec![TransferMode::Refer, TransferMode::Cold];
        let kept = check(&settings(vec![written.clone()]), &targets()).expect("kept");
        assert_eq!(kept[0].modes, vec![TransferMode::Cold, TransferMode::Refer]);
        written.modes = Vec::new();
        assert!(check(&settings(vec![written.clone()]), &targets()).is_err());
        written.modes = vec![TransferMode::Warm, TransferMode::Warm];
        assert!(check(&settings(vec![written]), &targets()).is_err());
    }

    #[test]
    fn a_description_is_one_trimmed_line_that_is_not_empty() {
        let mut written = destination("support", TransferTarget::Extension("201".into()));
        written.description = "  Orders  ".to_owned();
        assert_eq!(
            check(&settings(vec![written.clone()]), &targets()).expect("kept")[0].description,
            "Orders"
        );
        for refused in ["   ", "two\nlines", &"x".repeat(MAX_DESCRIPTION_CHARS + 1)] {
            written.description = refused.to_owned();
            assert!(
                check(&settings(vec![written.clone()]), &targets()).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_target_is_written_with_its_kind_as_the_key() {
        assert_eq!(
            serde_json::to_value(TransferTarget::Extension("201".into())).expect("json"),
            serde_json::json!({ "extension": "201" })
        );
        assert_eq!(
            serde_json::to_value(TransferTarget::RingGroup(vec!["201".into()])).expect("json"),
            serde_json::json!({ "ring_group": ["201"] })
        );
        let read: TransferTarget =
            serde_json::from_value(serde_json::json!({ "number": "+15550100" })).expect("read");
        assert_eq!(read, TransferTarget::Number("+15550100".to_owned()));
        assert!(
            serde_json::from_value::<TransferTarget>(serde_json::json!({ "trunk": "x" })).is_err()
        );
    }

    fn brief() -> TransferBrief {
        TransferBrief {
            destinations: ["support", "sales", "billing"]
                .into_iter()
                .map(|name| BriefDestination {
                    name: TransferDestinationName::new(name),
                    description: format!("{name} desk"),
                    modes: vec![TransferMode::Cold],
                })
                .collect(),
            any_number: true,
        }
    }

    #[test]
    fn a_brief_narrowed_to_a_subset_keeps_only_those_in_the_organisations_order() {
        let subset = [
            TransferDestinationName::new("billing"),
            TransferDestinationName::new("support"),
            TransferDestinationName::new("gone"),
        ];
        let narrowed = brief().narrowed(Some(&subset));
        let names: Vec<&str> = narrowed
            .destinations
            .iter()
            .map(|destination| destination.name.as_str())
            .collect();
        assert_eq!(names, vec!["support", "billing"]);
        assert!(narrowed.any_number);
        // The control: no subset is every one of them; an empty subset is none.
        assert_eq!(brief().narrowed(None), brief());
        assert!(brief().narrowed(Some(&[])).destinations.is_empty());
    }

    #[test]
    fn a_brief_destination_carries_no_target() {
        let told = serde_json::to_value(brief()).expect("json");
        assert_eq!(
            told["destinations"][0],
            serde_json::json!({ "name": "support", "description": "support desk", "modes": ["cold"] })
        );
        assert_eq!(told["any_number"], true);
    }

    #[test]
    fn a_target_names_the_extensions_and_queue_it_leads_to_and_nothing_else() {
        let alex = ExtensionId::new("201");
        let sam = ExtensionId::new("202");
        let queue = QueueId::new("11111111-1111-4111-8111-111111111111");
        assert!(target_names(
            &TransferTarget::Extension(alex.clone()),
            &Reference::Extension(&alex)
        ));
        assert!(!target_names(
            &TransferTarget::Extension(alex.clone()),
            &Reference::Extension(&sam)
        ));
        assert!(target_names(
            &TransferTarget::RingGroup(vec![alex.clone(), sam.clone()]),
            &Reference::Extension(&sam)
        ));
        assert!(target_names(
            &TransferTarget::Queue(queue.clone()),
            &Reference::Queue(&queue)
        ));
        assert!(!target_names(
            &TransferTarget::Number("201".to_owned()),
            &Reference::Extension(&alex)
        ));
    }

    fn presenting(
        target: TransferTarget,
        modes: &[TransferMode],
        caller_id: TransferCallerId,
    ) -> TransferSettings {
        settings(vec![TransferDestination {
            modes: modes.to_vec(),
            caller_id: Some(caller_id),
            ..destination("sales", target)
        }])
    }

    fn sales_number() -> TransferTarget {
        TransferTarget::Number("+15550199".to_owned())
    }

    fn own_number(number: &str) -> TransferCallerId {
        TransferCallerId::Number {
            number: number.to_owned(),
        }
    }

    #[test]
    fn every_kind_of_caller_id_is_kept_for_a_number_reached_cold_or_warm() {
        for caller_id in [
            TransferCallerId::Caller {},
            own_number("+15550100"),
            own_number("15550105"),
            TransferCallerId::Withheld {},
        ] {
            for modes in [
                vec![TransferMode::Cold],
                vec![TransferMode::Warm],
                vec![TransferMode::Cold, TransferMode::Warm],
                // Ignored for the refer, and said so in the docs, but not refused beside a mode it applies to.
                vec![TransferMode::Cold, TransferMode::Refer],
            ] {
                let kept = check(
                    &presenting(sales_number(), &modes, caller_id.clone()),
                    &targets(),
                )
                .expect("kept");
                assert_eq!(kept[0].caller_id, Some(caller_id.clone()), "{modes:?}");
            }
        }
        // The control: left out, none is kept, which is what a destination always was.
        let kept = check(
            &settings(vec![destination("sales", sales_number())]),
            &targets(),
        )
        .expect("kept");
        assert_eq!(kept[0].caller_id, None);
    }

    #[test]
    fn a_number_that_is_not_the_organisations_own_is_refused_as_a_caller_id() {
        for refused in [
            "+15550110",
            "+15550099",
            "+31201234567",
            "not a number",
            "",
            "0123",
        ] {
            let result = check(
                &presenting(sales_number(), &[TransferMode::Cold], own_number(refused)),
                &targets(),
            );
            let Err(Error::Invalid(message)) = result else {
                panic!("{refused:?} must be refused: {result:?}");
            };
            assert!(
                message.contains("caller ID") && message.contains("sales"),
                "{message}"
            );
        }
        // The control: the organisation's own numbers, under either spelling, are taken.
        for owned in ["+15550100", "+15550109", "15550104"] {
            assert!(
                check(
                    &presenting(sales_number(), &[TransferMode::Cold], own_number(owned)),
                    &targets()
                )
                .is_ok(),
                "{owned}"
            );
        }
    }

    #[test]
    fn a_caller_id_is_refused_for_a_destination_that_is_not_a_number() {
        for target in [
            TransferTarget::Extension("201".into()),
            TransferTarget::RingGroup(vec!["202".into(), "203".into()]),
            TransferTarget::Queue("11111111-1111-4111-8111-111111111111".into()),
        ] {
            for caller_id in [TransferCallerId::Caller {}, TransferCallerId::Withheld {}] {
                let result = check(
                    &presenting(target.clone(), &[TransferMode::Cold], caller_id),
                    &targets(),
                );
                let Err(Error::Invalid(message)) = result else {
                    panic!("{target:?} must refuse a caller ID: {result:?}");
                };
                assert!(message.contains("only to a number"), "{message}");
            }
            // The control: the same destination without one is taken.
            assert!(check(&settings(vec![destination("sales", target)]), &targets()).is_ok());
        }
    }

    #[test]
    fn a_caller_id_is_refused_for_a_destination_reached_only_by_refer() {
        let result = check(
            &presenting(
                sales_number(),
                &[TransferMode::Refer],
                TransferCallerId::Withheld {},
            ),
            &targets(),
        );
        let Err(Error::Invalid(message)) = result else {
            panic!("a refer-only destination must refuse a caller ID: {result:?}");
        };
        assert!(message.contains("only by refer"), "{message}");
        // The control: the same with cold beside it is taken, and so is a refer-only one without a caller ID.
        assert!(
            check(
                &presenting(
                    sales_number(),
                    &[TransferMode::Cold, TransferMode::Refer],
                    TransferCallerId::Withheld {}
                ),
                &targets()
            )
            .is_ok()
        );
        let mut plain = destination("sales", sales_number());
        plain.modes = vec![TransferMode::Refer];
        assert!(check(&settings(vec![plain]), &targets()).is_ok());
    }

    #[test]
    fn a_caller_id_is_written_with_its_kind_as_the_tag_and_nothing_else_is_read() {
        for (caller_id, json) in [
            (
                TransferCallerId::Caller {},
                serde_json::json!({ "kind": "caller" }),
            ),
            (
                own_number("+15550100"),
                serde_json::json!({ "kind": "number", "number": "+15550100" }),
            ),
            (
                TransferCallerId::Withheld {},
                serde_json::json!({ "kind": "withheld" }),
            ),
        ] {
            assert_eq!(serde_json::to_value(&caller_id).expect("json"), json);
            assert_eq!(
                serde_json::from_value::<TransferCallerId>(json).expect("read"),
                caller_id
            );
        }
        for refused in [
            serde_json::json!({ "kind": "trunk" }),
            serde_json::json!({ "kind": "number" }),
            serde_json::json!({ "kind": "caller", "number": "+15550100" }),
            serde_json::json!({}),
        ] {
            assert!(
                serde_json::from_value::<TransferCallerId>(refused.clone()).is_err(),
                "{refused}"
            );
        }
        // A destination without one reads and writes as it did before the field existed.
        let plain = destination("sales", sales_number());
        let json = serde_json::to_value(&plain).expect("json");
        assert!(json.get("caller_id").is_none(), "{json}");
        let read: TransferDestination = serde_json::from_value(json).expect("read");
        assert_eq!(read, plain);
    }

    #[test]
    fn a_number_given_up_since_the_write_is_no_longer_presented() {
        let tenant = TenantId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
        let owned = OwnedNumbers::new([(15550100, 15550109)]);
        let with = |caller_id| TransferDestination {
            caller_id: Some(caller_id),
            ..destination("sales", sales_number())
        };
        let mut given_up = with(own_number("+15550150"));
        presenting_only_what_is_owned(&mut given_up, &tenant, &owned);
        assert_eq!(given_up.caller_id, None);
        // The controls: a number still owned, and the two kinds that name none, are left as written.
        for caller_id in [
            own_number("+15550100"),
            TransferCallerId::Caller {},
            TransferCallerId::Withheld {},
        ] {
            let mut kept = with(caller_id.clone());
            presenting_only_what_is_owned(&mut kept, &tenant, &owned);
            assert_eq!(kept.caller_id, Some(caller_id));
        }
    }

    #[test]
    fn the_audit_summary_says_which_kind_of_caller_id_and_never_the_number() {
        let listed = vec![TransferDestination {
            caller_id: Some(own_number("+15550100")),
            ..destination("sales", sales_number())
        }];
        let line = summary(&listed, false, None, false);
        assert!(line.starts_with("sales (cold; caller id number)"), "{line}");
        assert!(!line.contains("5550100") && !line.contains("5550199"));
    }

    #[test]
    fn the_audit_summary_names_each_destination_and_never_a_target() {
        let listed = vec![TransferDestination {
            modes: vec![TransferMode::Cold, TransferMode::Warm],
            ..destination("sales", TransferTarget::Number("+15550100".to_owned()))
        }];
        let line = summary(&listed, true, None, false);
        assert_eq!(
            line,
            "sales (cold/warm); any number on; hold prompt none; silent hold off"
        );
        assert!(!line.contains("5550100"));
        let hold = PromptId::from("33333333-3333-4333-8333-333333333333");
        assert_eq!(
            summary(&[], false, Some(&hold), false),
            "no destinations; any number off; hold prompt 33333333-3333-4333-8333-333333333333; \
             silent hold off"
        );
        assert_eq!(
            summary(&[], false, None, true),
            "no destinations; any number off; hold prompt none; silent hold on"
        );
    }
}
