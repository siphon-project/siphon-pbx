//! How long the deployment keeps each kind of data, and the legal hold that suspends it.
//!
//! Two layers, as the receiver settings are. The operator's **policy** says, per kind, a default and the
//! range an organisation may choose within, and whether organisations may choose at all
//! ([`Rule`]). An organisation's **choice** ([`Choice`]) is one number of days per kind. What a kind is
//! really kept for is worked out by [`effective`], a pure function with no I/O, so the sweep, the console
//! and the tests all read the same rule.
//!
//! **A kind with no rule is kept as it always was**: the configured window for recorded audio and captured
//! SIP, for ever for everything else. **A kind with a rule is always a bounded range**: once the operator
//! sets one there is no "for ever" choice.
//!
//! A kind is only accepted here once a sweep enforces it ([`Kind::is_swept`]): a policy for data nothing
//! deletes would be a setting that does nothing.
//!
//! **Legal hold** stops deletion. The operator holds a whole organisation (every kind but SIP traces, whose
//! partitions hold every organisation's packets at once); an organisation holds a single call, and may not
//! lift a hold the operator placed ([`Hold`]).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;

/// The longest window a rule or a choice may name, in days: ten years.
pub const MAX_DAYS: i32 = 3650;

/// The first schema that has the retention tables and the hold columns. A node running an older release
/// would not honour a hold, so writing one while such a node is live is refused.
pub const SCHEMA: i32 = 109;

/// One kind of data a policy bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    CallHistory,
    Recordings,
    Transcripts,
    VoicemailHeard,
    VoicemailUnheard,
    SipTraces,
    AuditLog,
    DeliveryOutboxes,
    /// The frozen call detail records ([`crate::cdr`]): a billing record, so kept for ever until a rule says
    /// otherwise, and not cut short by the call history's window.
    Cdrs,
}

impl Kind {
    pub const ALL: [Self; 9] = [
        Self::CallHistory,
        Self::Recordings,
        Self::Transcripts,
        Self::VoicemailHeard,
        Self::VoicemailUnheard,
        Self::SipTraces,
        Self::AuditLog,
        Self::DeliveryOutboxes,
        Self::Cdrs,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CallHistory => "call_history",
            Self::Recordings => "recordings",
            Self::Transcripts => "transcripts",
            Self::VoicemailHeard => "voicemail_heard",
            Self::VoicemailUnheard => "voicemail_unheard",
            Self::SipTraces => "sip_traces",
            Self::AuditLog => "audit_log",
            Self::DeliveryOutboxes => "delivery_outboxes",
            Self::Cdrs => "cdrs",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    /// Whether a sweep enforces this kind in this release. **The one list to extend when a sweep lands**:
    /// the API, `retention apply` and the writes here all refuse a kind that is not in it.
    pub fn is_swept(self) -> bool {
        matches!(
            self,
            Self::CallHistory
                | Self::Recordings
                | Self::Transcripts
                | Self::AuditLog
                | Self::SipTraces
                | Self::DeliveryOutboxes
                | Self::Cdrs
                | Self::VoicemailHeard
                | Self::VoicemailUnheard
        )
    }

    /// Whether an organisation may ever choose this kind's window. SIP traces are the deployment's: one
    /// partition holds every organisation's packets.
    pub fn organisation_may_ever_choose(self) -> bool {
        self != Self::SipTraces
    }

    /// Why a write for this kind is refused, or `None` when it is accepted.
    pub fn refusal(self) -> Option<String> {
        (!self.is_swept()).then(|| {
            format!(
                "{} is not swept by this release, so a policy for it would not be enforced and is not accepted",
                self.as_str()
            )
        })
    }
}

/// The operator's policy for one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub default_days: i32,
    pub min_days: i32,
    pub max_days: i32,
    #[serde(default)]
    pub organisations_may_change: bool,
}

impl Rule {
    /// Whether the numbers form a range: `1 <= min <= default <= max <= 3650`.
    pub fn check(&self, kind: Kind) -> Result<()> {
        let name = kind.as_str();
        if self.min_days < 1 || self.max_days > MAX_DAYS {
            return Err(Error::Invalid(format!(
                "{name}: min_days and max_days must lie from 1 to {MAX_DAYS}"
            )));
        }
        if !(self.min_days <= self.default_days && self.default_days <= self.max_days) {
            return Err(Error::Invalid(format!(
                "{name}: the default must lie within min_days..max_days"
            )));
        }
        if self.organisations_may_change && !kind.organisation_may_ever_choose() {
            return Err(Error::Invalid(format!(
                "{name} cannot be changed by organisations: its storage is shared by all of them"
            )));
        }
        Ok(())
    }

    fn clamp(&self, days: i32) -> i32 {
        days.clamp(self.min_days, self.max_days)
    }
}

/// Who set an organisation's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetBy {
    Organisation,
    Operator,
}

impl SetBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Organisation => "organisation",
            Self::Operator => "operator",
        }
    }
}

/// An organisation's value for a kind, and who set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Choice {
    pub days: i32,
    pub set_by: SetBy,
}

/// What a kind is kept for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Retention {
    /// Not deleted by age.
    Forever,
    /// Deleted once older than `days`. `clamped` says the value is not what was stored: the range moved, or
    /// another kind's window cuts this one short.
    Days { days: i32, clamped: bool },
    /// Not deleted at all, whatever the age: the organisation is under legal hold.
    Held,
}

/// What one kind is kept for, from the operator's `rule`, the configured window it falls back to when
/// there is no rule, and the organisation's `choice`. Pure.
///
/// An operator's value applies even where organisations may not change the kind; an organisation's own is
/// ignored unless they may. Either is clamped into the range when read, and never rewritten.
pub fn effective(
    rule: Option<&Rule>,
    fallback_days: Option<i32>,
    choice: Option<Choice>,
) -> Retention {
    let Some(rule) = rule else {
        return fallback_days.map_or(Retention::Forever, |days| Retention::Days {
            days,
            clamped: false,
        });
    };
    let wanted = match choice {
        Some(choice) if choice.set_by == SetBy::Operator => choice.days,
        Some(choice) if rule.organisations_may_change => choice.days,
        _ => rule.default_days,
    };
    let days = rule.clamp(wanted);
    Retention::Days {
        days,
        clamped: days != wanted,
    }
}

/// The operator's size limits, which are not a number of days.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Most messages a mailbox keeps: past it the oldest heard messages go, never an unheard one, so a mailbox
    /// holding nothing but unheard messages stays over it until they are heard or their own window ends.
    #[serde(default)]
    pub voicemail_max_messages: Option<i32>,
    /// The most bytes the SIP trace partitions may hold together: the oldest whole day goes first.
    #[serde(default)]
    pub sip_traces_max_bytes: Option<i64>,
}

impl Limits {
    pub fn check(&self) -> Result<()> {
        if self
            .voicemail_max_messages
            .is_some_and(|messages| messages < 1)
        {
            return Err(Error::Invalid(
                "voicemail_max_messages must be at least 1".to_owned(),
            ));
        }
        if self.sip_traces_max_bytes.is_some_and(|bytes| bytes < 1) {
            return Err(Error::Invalid(
                "sip_traces_max_bytes must be at least 1".to_owned(),
            ));
        }
        Ok(())
    }
}

/// The windows the deployment is configured with, which a kind with no rule falls back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fallbacks {
    pub recording_days: u16,
    pub capture_days: u16,
}

impl Fallbacks {
    fn days(self, kind: Kind) -> Option<i32> {
        match kind {
            Kind::Recordings => Some(i32::from(self.recording_days)),
            Kind::SipTraces => Some(i32::from(self.capture_days)),
            _ => None,
        }
    }
}

/// The operator's whole policy: a rule per kind that has one, and the limits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub rules: BTreeMap<Kind, Rule>,
    #[serde(default)]
    pub limits: Limits,
}

impl Policy {
    /// Refuse a policy that names a kind no sweep enforces, a range that is not one, or a limit this
    /// release does not honour. Every refusal is for the whole policy: nothing is half applied.
    pub fn check(&self) -> Result<()> {
        for (kind, rule) in &self.rules {
            if let Some(reason) = kind.refusal() {
                return Err(Error::Invalid(reason));
            }
            rule.check(*kind)?;
        }
        self.limits.check()
    }

    /// What `kind` is kept for in an organisation with these `choices`, before another kind's window and
    /// legal hold are looked at ([`resolve`] does both).
    fn one(&self, kind: Kind, fallbacks: Fallbacks, choices: &BTreeMap<Kind, Choice>) -> Retention {
        effective(
            self.rules.get(&kind),
            fallbacks.days(kind),
            choices.get(&kind).copied(),
        )
    }
}

/// What every kind is kept for in one organisation.
///
/// Recordings and transcripts live in a call's row, so they are cut short by the call history's window; an
/// unheard voicemail is never kept for less than a heard one. An organisation under legal hold keeps
/// everything but SIP traces, which are not its own.
pub fn resolve(
    policy: &Policy,
    fallbacks: Fallbacks,
    choices: &BTreeMap<Kind, Choice>,
    held: bool,
) -> BTreeMap<Kind, Retention> {
    let mut resolved: BTreeMap<Kind, Retention> = Kind::ALL
        .into_iter()
        .map(|kind| (kind, policy.one(kind, fallbacks, choices)))
        .collect();
    let history = resolved[&Kind::CallHistory];
    for kind in [Kind::Recordings, Kind::Transcripts] {
        if let Retention::Days { days: cut, .. } = history {
            let cut_short = match resolved[&kind] {
                Retention::Forever => true,
                Retention::Days { days, .. } => days > cut,
                Retention::Held => false,
            };
            if cut_short {
                resolved.insert(
                    kind,
                    Retention::Days {
                        days: cut,
                        clamped: true,
                    },
                );
            }
        }
    }
    let heard = resolved[&Kind::VoicemailHeard];
    let unheard = resolved[&Kind::VoicemailUnheard];
    let raised = match (heard, unheard) {
        (Retention::Forever, Retention::Days { .. }) => Some(Retention::Forever),
        (Retention::Days { days: heard, .. }, Retention::Days { days: unheard, .. })
            if unheard < heard =>
        {
            Some(Retention::Days {
                days: heard,
                clamped: true,
            })
        }
        _ => None,
    };
    if let Some(raised) = raised {
        resolved.insert(Kind::VoicemailUnheard, raised);
    }
    if held {
        for kind in Kind::ALL {
            if kind != Kind::SipTraces {
                resolved.insert(kind, Retention::Held);
            }
        }
    }
    resolved
}

// ---------------------------------------------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------------------------------------------

/// The operator's policy as stored. A kind this release does not know is skipped, so a release that
/// sweeps more can be rolled back without the older one failing on its rows.
pub async fn load_policy(client: &impl GenericClient) -> Result<Policy> {
    let mut policy = Policy::default();
    for row in client
        .query(
            "SELECT kind, default_days, min_days, max_days, organisations_may_change
             FROM deployment_retention",
            &[],
        )
        .await?
    {
        let name: String = row.get(0);
        let Some(kind) = Kind::parse(&name) else {
            continue;
        };
        policy.rules.insert(
            kind,
            Rule {
                default_days: row.get(1),
                min_days: row.get(2),
                max_days: row.get(3),
                organisations_may_change: row.get(4),
            },
        );
    }
    let limits = client
        .query_one(
            "SELECT voicemail_max_messages, sip_traces_max_bytes FROM deployment_retention_limits",
            &[],
        )
        .await?;
    policy.limits = Limits {
        voicemail_max_messages: limits.get(0),
        sip_traces_max_bytes: limits.get(1),
    };
    Ok(policy)
}

/// An organisation's values, by kind.
pub async fn load_choices(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<BTreeMap<Kind, Choice>> {
    let mut choices = BTreeMap::new();
    for row in client
        .query(
            "SELECT kind, days, set_by FROM tenant_retention WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    {
        let name: String = row.get(0);
        let set_by: String = row.get(2);
        let Some(kind) = Kind::parse(&name) else {
            continue;
        };
        let set_by = match set_by.as_str() {
            "operator" => SetBy::Operator,
            _ => SetBy::Organisation,
        };
        choices.insert(
            kind,
            Choice {
                days: row.get(1),
                set_by,
            },
        );
    }
    Ok(choices)
}

/// How long `tenant` keeps a voicemail message, in days: heard first, then unheard. `None` is for ever, and is
/// both of them while the organisation is held. Neither kind has a configured fallback, so a deployment with no
/// rule keeps every message, as before.
pub async fn voicemail_days(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<(Option<i32>, Option<i32>)> {
    const NO_FALLBACK: Fallbacks = Fallbacks {
        recording_days: 0,
        capture_days: 0,
    };
    let held: bool = client
        .query_opt(
            "SELECT legal_hold_at IS NOT NULL FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let policy = load_policy(client).await?;
    let choices = load_choices(client, tenant).await?;
    let resolved = resolve(&policy, NO_FALLBACK, &choices, held);
    let days = |kind: Kind| match resolved[&kind] {
        Retention::Days { days, .. } => Some(days),
        Retention::Forever | Retention::Held => None,
    };
    Ok((days(Kind::VoicemailHeard), days(Kind::VoicemailUnheard)))
}

/// Refuse while a node that does not honour holds or retention settings is live. A policy or hold written
/// then would be silently ignored by that node's sweep, so the write waits for the upgrade to finish.
async fn require_cluster_ready(client: &impl GenericClient) -> Result<()> {
    let behind: bool = client
        .query_one(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM instances WHERE instances.schema_version < $1 AND {})",
                crate::instances::is_live("instances")
            ),
            &[&SCHEMA],
        )
        .await?
        .get(0);
    if behind {
        return Err(Error::Conflict(
            "a node of this deployment still runs a release that does not know retention settings or legal hold; finish the upgrade first"
                .to_owned(),
        ));
    }
    Ok(())
}

/// What `kind` is configured as, for the operator's view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindView {
    pub kind: Kind,
    /// Whether this release enforces the kind. Only a swept kind accepts a rule.
    pub swept: bool,
    pub rule: Option<Rule>,
    /// The configured window the kind falls back to with no rule, in days. Null where it is kept for ever.
    pub fallback_days: Option<i32>,
}

/// The deployment's policy as the operator reads it: every kind, with or without a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyView {
    pub kinds: Vec<KindView>,
    pub limits: Limits,
}

pub async fn policy_view(client: &impl GenericClient, fallbacks: Fallbacks) -> Result<PolicyView> {
    let policy = load_policy(client).await?;
    Ok(PolicyView {
        kinds: Kind::ALL
            .into_iter()
            .map(|kind| KindView {
                kind,
                swept: kind.is_swept(),
                rule: policy.rules.get(&kind).copied(),
                fallback_days: fallbacks.days(kind),
            })
            .collect(),
        limits: policy.limits,
    })
}

/// What applying a policy did, or with `write` false would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Each kind (and `limits`) whose stored value differed, in kind order.
    pub changed: Vec<String>,
    pub written: bool,
}

/// Make `wanted` the deployment's whole policy: a kind with no rule in it has its rule removed. In one
/// transaction, one audit entry per change; nothing differing writes and records nothing. With `write` false
/// the same checks run and nothing is written.
pub async fn apply_policy(
    database: &Database,
    by: &SessionOperator,
    wanted: &Policy,
    write: bool,
) -> Result<Applied> {
    wanted.check()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    require_cluster_ready(&transaction).await?;
    transaction
        .execute(
            "LOCK TABLE deployment_retention IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    let current = load_policy(&transaction).await?;
    let mut changed = Vec::new();
    for kind in Kind::ALL {
        match (current.rules.get(&kind), wanted.rules.get(&kind)) {
            (before, after) if before == after => {}
            (_, Some(rule)) => {
                changed.push(kind.as_str().to_owned());
                if write {
                    transaction
                        .execute(
                            "INSERT INTO deployment_retention
                                 (kind, default_days, min_days, max_days, organisations_may_change)
                             VALUES ($1, $2, $3, $4, $5)
                             ON CONFLICT (kind) DO UPDATE SET
                                 default_days = EXCLUDED.default_days, min_days = EXCLUDED.min_days,
                                 max_days = EXCLUDED.max_days,
                                 organisations_may_change = EXCLUDED.organisations_may_change,
                                 updated_at = now()",
                            &[
                                &kind.as_str(),
                                &rule.default_days,
                                &rule.min_days,
                                &rule.max_days,
                                &rule.organisations_may_change,
                            ],
                        )
                        .await?;
                    audit::record(
                        &transaction,
                        None,
                        Actor::Operator(by),
                        "deployment_retention.set",
                        &format!(
                            "{}: default {} days, range {}..{}, organisations {} change it",
                            kind.as_str(),
                            rule.default_days,
                            rule.min_days,
                            rule.max_days,
                            if rule.organisations_may_change {
                                "may"
                            } else {
                                "may not"
                            }
                        ),
                    )
                    .await?;
                }
            }
            (Some(_), None) => {
                changed.push(kind.as_str().to_owned());
                if write {
                    transaction
                        .execute(
                            "DELETE FROM deployment_retention WHERE kind = $1",
                            &[&kind.as_str()],
                        )
                        .await?;
                    audit::record(
                        &transaction,
                        None,
                        Actor::Operator(by),
                        "deployment_retention.cleared",
                        kind.as_str(),
                    )
                    .await?;
                }
            }
            (None, None) => {}
        }
    }
    if current.limits != wanted.limits {
        changed.push("limits".to_owned());
        if write {
            transaction
                .execute(
                    "UPDATE deployment_retention_limits
                     SET voicemail_max_messages = $1, sip_traces_max_bytes = $2, updated_at = now()",
                    &[
                        &wanted.limits.voicemail_max_messages,
                        &wanted.limits.sip_traces_max_bytes,
                    ],
                )
                .await?;
            audit::record(
                &transaction,
                None,
                Actor::Operator(by),
                "deployment_retention.set",
                &format!(
                    "limits: sip traces {}",
                    wanted
                        .limits
                        .sip_traces_max_bytes
                        .map_or_else(|| "unbounded".to_owned(), |bytes| format!("{bytes} bytes"))
                ),
            )
            .await?;
        }
    }
    let written = write && !changed.is_empty();
    transaction.commit().await?;
    Ok(Applied { changed, written })
}

// ---------------------------------------------------------------------------------------------------------------
// An organisation's values
// ---------------------------------------------------------------------------------------------------------------

/// One kind as an organisation sees it. Only kinds the operator has a rule for are listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationKind {
    pub kind: Kind,
    pub default_days: i32,
    pub min_days: i32,
    pub max_days: i32,
    /// Whether the organisation may set its own value. False shows the operator's value read only.
    pub may_change: bool,
    /// The value stored for the organisation, if any, and who set it.
    pub choice: Option<Choice>,
    /// What the kind is kept for now.
    pub effective: Retention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationView {
    /// Whether the operator holds the organisation: nothing is deleted by age while it does.
    pub held: bool,
    pub kinds: Vec<OrganisationKind>,
}

/// An organisation's view: what the operator bounded and what each kind is kept for.
pub async fn organisation(
    client: &impl GenericClient,
    tenant: &TenantId,
    fallbacks: Fallbacks,
) -> Result<OrganisationView> {
    let held: bool = client
        .query_opt(
            "SELECT legal_hold_at IS NOT NULL FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let policy = load_policy(client).await?;
    let choices = load_choices(client, tenant).await?;
    let resolved = resolve(&policy, fallbacks, &choices, held);
    let kinds = Kind::ALL
        .into_iter()
        .filter(|kind| kind.is_swept() && kind.organisation_may_ever_choose())
        .filter_map(|kind| {
            let rule = policy.rules.get(&kind)?;
            Some(OrganisationKind {
                kind,
                default_days: rule.default_days,
                min_days: rule.min_days,
                max_days: rule.max_days,
                may_change: rule.organisations_may_change,
                choice: choices.get(&kind).copied(),
                effective: resolved[&kind],
            })
        })
        .collect();
    Ok(OrganisationView { held, kinds })
}

/// Every organisation with what its kinds are kept for: the operator's page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationEntry {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub view: OrganisationView,
}

pub async fn organisations(
    client: &impl GenericClient,
    fallbacks: Fallbacks,
) -> Result<Vec<OrganisationEntry>> {
    let rows = client
        .query("SELECT id::text, name FROM tenants ORDER BY name, id", &[])
        .await?;
    let mut entries = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: String = row.get(0);
        let view = organisation(client, &TenantId::new(id.clone()), fallbacks).await?;
        entries.push(OrganisationEntry {
            id,
            name: row.get(1),
            view,
        });
    }
    Ok(entries)
}

fn check_kind_for_choice(kind: Kind) -> Result<()> {
    if let Some(reason) = kind.refusal() {
        return Err(Error::Invalid(reason));
    }
    if !kind.organisation_may_ever_choose() {
        return Err(Error::Invalid(format!(
            "{} is the deployment's: one partition holds every organisation's packets",
            kind.as_str()
        )));
    }
    Ok(())
}

/// Set an organisation's value for `kind`. An organisation's own user may only where the operator allows the
/// kind to change (409 otherwise); the operator may always. Either way the value must lie within the
/// operator's range (422), and a kind with no rule has nothing to be chosen within (409).
pub async fn set_choice(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    kind: Kind,
    days: i32,
) -> Result<Choice> {
    check_kind_for_choice(kind)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    require_cluster_ready(&transaction).await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let policy = load_policy(&transaction).await?;
    let Some(rule) = policy.rules.get(&kind) else {
        return Err(Error::Conflict(format!(
            "the operator has set no retention policy for {}, so there is nothing to choose within",
            kind.as_str()
        )));
    };
    let set_by = match by {
        Actor::User(_) => SetBy::Organisation,
        Actor::Operator(_) => SetBy::Operator,
    };
    if set_by == SetBy::Organisation && !rule.organisations_may_change {
        return Err(Error::Conflict(format!(
            "the operator does not let organisations change how long {} are kept",
            kind.as_str()
        )));
    }
    if days < rule.min_days || days > rule.max_days {
        return Err(Error::Invalid(format!(
            "{} must be kept between {} and {} days",
            kind.as_str(),
            rule.min_days,
            rule.max_days
        )));
    }
    transaction
        .execute(
            "INSERT INTO tenant_retention (tenant_id, kind, days, set_by)
             VALUES ($1::text::uuid, $2, $3, $4)
             ON CONFLICT (tenant_id, kind) DO UPDATE
                 SET days = EXCLUDED.days, set_by = EXCLUDED.set_by, updated_at = now()",
            &[&tenant.as_str(), &kind.as_str(), &days, &set_by.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "retention.set",
        &format!("{}: {days} days", kind.as_str()),
    )
    .await?;
    transaction.commit().await?;
    Ok(Choice { days, set_by })
}

/// Remove an organisation's value for `kind`, so the operator's default applies again. An organisation's own
/// user may only where the kind may be changed; removing nothing is not an error and records nothing.
pub async fn clear_choice(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    kind: Kind,
) -> Result<()> {
    check_kind_for_choice(kind)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    require_cluster_ready(&transaction).await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    if matches!(by, Actor::User(_)) {
        let may: bool = load_policy(&transaction)
            .await?
            .rules
            .get(&kind)
            .is_some_and(|rule| rule.organisations_may_change);
        if !may {
            return Err(Error::Conflict(format!(
                "the operator does not let organisations change how long {} are kept",
                kind.as_str()
            )));
        }
    }
    let removed = transaction
        .execute(
            "DELETE FROM tenant_retention WHERE tenant_id = $1::text::uuid AND kind = $2",
            &[&tenant.as_str(), &kind.as_str()],
        )
        .await?;
    if removed > 0 {
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "retention.cleared",
            kind.as_str(),
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------
// Legal hold
// ---------------------------------------------------------------------------------------------------------------

/// Who placed a call's hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Hold {
    Operator,
    Organisation,
}

impl Hold {
    /// The hold a stored `legal_hold_by` names.
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Operator, Self::Organisation]
            .into_iter()
            .find(|hold| hold.as_str() == text)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Organisation => "organisation",
        }
    }
}

/// Hold or release a whole organisation: the operator's alone. Idempotent; only a change is recorded.
pub async fn set_organisation_hold(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    held: bool,
) -> Result<bool> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    require_cluster_ready(&transaction).await?;
    let before: bool = transaction
        .query_opt(
            "SELECT legal_hold_at IS NOT NULL FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    if before != held {
        transaction
            .execute(
                "UPDATE tenants SET legal_hold_at = CASE WHEN $2 THEN now() END WHERE id = $1::text::uuid",
                &[&tenant.as_str(), &held],
            )
            .await?;
        audit::record(
            &transaction,
            Some(tenant),
            Actor::Operator(by),
            if held {
                "legal_hold.placed"
            } else {
                "legal_hold.lifted"
            },
            "organisation",
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(held)
}

/// Hold one call of `tenant`. An organisation's user holds it as the organisation, an operator as the
/// operator; a hold already there stays, except that the operator's replaces the organisation's. 404 for a
/// call that is not the organisation's.
pub async fn hold_call(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    call_id: &str,
) -> Result<Hold> {
    if !crate::is_uuid(call_id) {
        return Err(Error::NotFound("call"));
    }
    let placing = match by {
        Actor::User(_) => Hold::Organisation,
        Actor::Operator(_) => Hold::Operator,
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    require_cluster_ready(&transaction).await?;
    let row = transaction
        .query_opt(
            "SELECT legal_hold_by FROM calls
             WHERE id = $1::text::uuid AND tenant_id = $2::text::uuid FOR NO KEY UPDATE",
            &[&call_id, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("call"))?;
    let existing: Option<String> = row.get(0);
    let kept = match (existing.as_deref(), placing) {
        (Some("operator"), _) => Hold::Operator,
        (Some(_), Hold::Organisation) => Hold::Organisation,
        _ => placing,
    };
    if existing.as_deref() != Some(kept.as_str()) {
        transaction
            .execute(
                "UPDATE calls SET legal_hold_at = coalesce(legal_hold_at, now()), legal_hold_by = $2
                 WHERE id = $1::text::uuid",
                &[&call_id, &kept.as_str()],
            )
            .await?;
        audit::record(&transaction, Some(tenant), by, "legal_hold.placed", call_id).await?;
    }
    transaction.commit().await?;
    Ok(kept)
}

/// Release a call's hold. An organisation's user cannot lift the one the operator placed (409); the
/// operator lifts any. Releasing a call that is not held is not an error and records nothing.
pub async fn release_call(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    call_id: &str,
) -> Result<()> {
    if !crate::is_uuid(call_id) {
        return Err(Error::NotFound("call"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    require_cluster_ready(&transaction).await?;
    let row = transaction
        .query_opt(
            "SELECT legal_hold_by FROM calls
             WHERE id = $1::text::uuid AND tenant_id = $2::text::uuid FOR NO KEY UPDATE",
            &[&call_id, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("call"))?;
    let existing: Option<String> = row.get(0);
    if let Some(placed_by) = existing {
        if placed_by == "operator" && matches!(by, Actor::User(_)) {
            return Err(Error::Conflict(
                "this call is held by the operator, and only the operator can lift that".to_owned(),
            ));
        }
        transaction
            .execute(
                "UPDATE calls SET legal_hold_at = NULL, legal_hold_by = NULL WHERE id = $1::text::uuid",
                &[&call_id],
            )
            .await?;
        audit::record(&transaction, Some(tenant), by, "legal_hold.lifted", call_id).await?;
    }
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(
        default_days: i32,
        min_days: i32,
        max_days: i32,
        organisations_may_change: bool,
    ) -> Rule {
        Rule {
            default_days,
            min_days,
            max_days,
            organisations_may_change,
        }
    }

    fn organisation(days: i32) -> Choice {
        Choice {
            days,
            set_by: SetBy::Organisation,
        }
    }

    fn operator(days: i32) -> Choice {
        Choice {
            days,
            set_by: SetBy::Operator,
        }
    }

    const FALLBACKS: Fallbacks = Fallbacks {
        recording_days: 30,
        capture_days: 7,
    };

    fn days(days: i32) -> Retention {
        Retention::Days {
            days,
            clamped: false,
        }
    }

    #[test]
    fn no_rule_falls_back_to_the_configured_window_or_for_ever() {
        assert_eq!(effective(None, Some(30), None), days(30));
        assert_eq!(effective(None, None, None), Retention::Forever);
        // A stored choice with no rule behind it changes nothing.
        assert_eq!(effective(None, Some(30), Some(organisation(5))), days(30));
    }

    #[test]
    fn a_rule_gives_its_default_and_an_organisation_choice_only_where_allowed() {
        let open = rule(90, 30, 365, true);
        let closed = rule(90, 30, 365, false);
        assert_eq!(effective(Some(&open), None, None), days(90));
        assert_eq!(
            effective(Some(&open), None, Some(organisation(45))),
            days(45)
        );
        // The control beside it: the same choice is ignored where the kind is closed.
        assert_eq!(
            effective(Some(&closed), None, Some(organisation(45))),
            days(90)
        );
    }

    #[test]
    fn an_operator_value_applies_even_where_organisations_may_not_change_the_kind() {
        let closed = rule(90, 30, 365, false);
        assert_eq!(effective(Some(&closed), None, Some(operator(60))), days(60));
    }

    #[test]
    fn a_value_outside_the_range_is_clamped_on_read_and_says_so() {
        let narrowed = rule(90, 60, 120, true);
        assert_eq!(
            effective(Some(&narrowed), None, Some(organisation(10))),
            Retention::Days {
                days: 60,
                clamped: true
            }
        );
        assert_eq!(
            effective(Some(&narrowed), None, Some(operator(500))),
            Retention::Days {
                days: 120,
                clamped: true
            }
        );
        assert_eq!(
            effective(Some(&narrowed), None, Some(organisation(100))),
            days(100)
        );
    }

    #[test]
    fn recordings_and_transcripts_are_cut_short_by_the_call_history() {
        let mut policy = Policy::default();
        policy
            .rules
            .insert(Kind::CallHistory, rule(40, 1, 400, false));
        policy
            .rules
            .insert(Kind::Recordings, rule(90, 1, 400, false));
        let resolved = resolve(&policy, FALLBACKS, &BTreeMap::new(), false);
        assert_eq!(
            resolved[&Kind::Recordings],
            Retention::Days {
                days: 40,
                clamped: true
            }
        );
        // Transcripts had no rule and would be kept for ever: the history still ends them.
        assert_eq!(
            resolved[&Kind::Transcripts],
            Retention::Days {
                days: 40,
                clamped: true
            }
        );
        // The control: a recording window already shorter is left alone.
        policy
            .rules
            .insert(Kind::Recordings, rule(10, 1, 400, false));
        assert_eq!(
            resolve(&policy, FALLBACKS, &BTreeMap::new(), false)[&Kind::Recordings],
            days(10)
        );
    }

    #[test]
    fn an_unheard_voicemail_is_kept_at_least_as_long_as_a_heard_one() {
        let mut policy = Policy::default();
        policy
            .rules
            .insert(Kind::VoicemailHeard, rule(60, 1, 400, false));
        policy
            .rules
            .insert(Kind::VoicemailUnheard, rule(20, 1, 400, false));
        assert_eq!(
            resolve(&policy, FALLBACKS, &BTreeMap::new(), false)[&Kind::VoicemailUnheard],
            Retention::Days {
                days: 60,
                clamped: true
            }
        );
        policy
            .rules
            .insert(Kind::VoicemailUnheard, rule(90, 1, 400, false));
        assert_eq!(
            resolve(&policy, FALLBACKS, &BTreeMap::new(), false)[&Kind::VoicemailUnheard],
            days(90)
        );
    }

    #[test]
    fn a_held_organisation_keeps_everything_but_sip_traces() {
        let mut policy = Policy::default();
        policy
            .rules
            .insert(Kind::Recordings, rule(30, 1, 400, false));
        policy.rules.insert(Kind::SipTraces, rule(7, 1, 30, false));
        let held = resolve(&policy, FALLBACKS, &BTreeMap::new(), true);
        for kind in Kind::ALL {
            if kind == Kind::SipTraces {
                assert_eq!(held[&kind], days(7), "traces are not the organisation's");
            } else {
                assert_eq!(held[&kind], Retention::Held, "{kind:?}");
            }
        }
        // The control: the same organisation not held is bounded.
        assert_eq!(
            resolve(&policy, FALLBACKS, &BTreeMap::new(), false)[&Kind::Recordings],
            days(30)
        );
    }

    #[test]
    fn with_no_policy_the_configured_windows_hold_and_the_rest_is_kept_for_ever() {
        let resolved = resolve(&Policy::default(), FALLBACKS, &BTreeMap::new(), false);
        assert_eq!(resolved[&Kind::Recordings], days(30));
        assert_eq!(resolved[&Kind::SipTraces], days(7));
        assert_eq!(resolved[&Kind::CallHistory], Retention::Forever);
        assert_eq!(resolved[&Kind::AuditLog], Retention::Forever);
    }

    #[test]
    fn a_rule_is_a_bounded_range_and_a_kind_nothing_sweeps_is_refused() {
        assert!(rule(30, 1, 365, false).check(Kind::Recordings).is_ok());
        assert!(rule(30, 31, 365, false).check(Kind::Recordings).is_err());
        assert!(rule(400, 1, 365, false).check(Kind::Recordings).is_err());
        assert!(rule(30, 0, 365, false).check(Kind::Recordings).is_err());
        assert!(
            rule(30, 1, MAX_DAYS + 1, false)
                .check(Kind::Recordings)
                .is_err()
        );
        assert!(rule(7, 1, 30, true).check(Kind::SipTraces).is_err());
        let mut policy = Policy::default();
        policy
            .rules
            .insert(Kind::Recordings, rule(30, 1, 365, true));
        assert!(policy.check().is_ok());
        policy
            .rules
            .insert(Kind::VoicemailHeard, rule(30, 1, 365, true));
        assert!(policy.check().is_ok(), "voicemail is swept now");
        for kind in Kind::ALL {
            assert!(kind.is_swept(), "{kind:?}");
            assert!(kind.refusal().is_none(), "{kind:?}");
        }
    }

    #[test]
    fn a_voicemail_size_limit_must_be_at_least_one_message() {
        let limit = |messages| Limits {
            voicemail_max_messages: messages,
            sip_traces_max_bytes: None,
        };
        assert!(limit(Some(50)).check().is_ok());
        assert!(limit(Some(1)).check().is_ok());
        assert!(limit(Some(0)).check().is_err());
        assert!(limit(Some(-3)).check().is_err());
        assert!(limit(None).check().is_ok());
        assert!(
            Limits {
                voicemail_max_messages: None,
                sip_traces_max_bytes: Some(1 << 30)
            }
            .check()
            .is_ok()
        );
        assert!(
            Limits {
                voicemail_max_messages: None,
                sip_traces_max_bytes: Some(0)
            }
            .check()
            .is_err()
        );
    }

    #[test]
    fn every_kind_names_itself_as_the_database_does() {
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(Kind::parse("nothing"), None);
    }
}
