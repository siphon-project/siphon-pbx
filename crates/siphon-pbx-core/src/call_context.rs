//! What a voice bot may be told about whose call it is serving.
//!
//! A brief carries the block's instructions and the call's own identifier, and nothing about the caller,
//! unless the bot's own `context` setting says otherwise. That setting is the whole of the decision and it
//! is made per bot, by whoever owns the bot: an organisation's administrator for its own, the operator for
//! the one the deployment provides. It defaults to [`BotContext::None`], so a bot nobody touched is told
//! exactly what every bot was told before this existed.
//!
//! **The shape is versioned** ([`CONTEXT_VERSION`]) because a bot author writes code against it. A field
//! may be added within a version; a field is never renamed, retyped or given a new meaning without the
//! version moving.
//!
//! **Only what the PBX genuinely has is sent.** Every field is read from the INVITE as siphon-sip handed it
//! over, from the organisation's own settings, or from the trunk the call's source was recognised as. A
//! field this release has no real source for is not in the shape at all rather than sent as a constant
//! (`docs/architecture.md` lists what was left out and why).
//!
//! **A caller who withheld their identity stays withheld**, whatever the bot's setting: see
//! [`withheld`] for exactly what the PBX takes as a withheld identity.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::model::FlowDirection;
use siphon_pbx_flow::numbers::{self, NumberPlan};
use siphon_pbx_flow::path::{CallStep, StepKind};
use tokio_postgres::GenericClient;

use crate::error::{Error, Result, parse_stored};
use crate::locale::Locale;
use crate::transfer_destinations::{BriefDestination, TransferBrief};
use crate::{TenantId, TrunkId, is_uuid};

/// The version of [`CallContext`]'s shape that this release emits.
///
/// Still 1 with `national` on `called` and `caller`: the contract above lets a field be added within a
/// version, and that one is optional, absent wherever it has no true value, and changes nothing a bot
/// written against the first shape reads (`number` keeps its meaning). A bot that does not know it passes
/// over it; one that does must treat it as optional, as it would have to anyway.
///
/// Still 1 with `destinations` and `any_number` too, for the same reason: two fields added beside the
/// others, with no existing field renamed, retyped or given a new meaning. A bot written against the earlier
/// shape never reads them; one written against this one may rely on both being present at `organisation`
/// and `full`.
pub const CONTEXT_VERSION: u8 = 1;

/// How much of a call a bot's brief carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotContext {
    /// The block's instructions and the call's identifier, and nothing about whose call it is.
    #[default]
    None,
    /// Also which organisation the call belongs to.
    Organisation,
    /// Also which number was called, who called it, which way the call is going, over which trunk, and what the call went through before it reached the bot.
    Full,
}

impl BotContext {
    /// Every setting, in the order a picker lists them.
    pub const ALL: [Self; 3] = [Self::None, Self::Organisation, Self::Full];

    /// The name stored and sent.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Organisation => "organisation",
            Self::Full => "full",
        }
    }

    /// What a bot set to this is told on every call, in a sentence a console prints as it stands.
    ///
    /// Here rather than in the browser, as an AI provider's `sends` is: it describes what [`build`] puts in
    /// a brief, and a copy written anywhere else is a copy that drifts from it.
    pub fn sends(self) -> &'static str {
        match self {
            Self::None => {
                "The bot is told the block's instructions and the call's identifier, and nothing about whose call it is."
            }
            Self::Organisation => {
                "The bot is also told which organisation the call belongs to: its id, name, time zone, language and external reference, and the names and descriptions of its transfer destinations (never where they lead). Nothing about the caller."
            }
            Self::Full => {
                "The bot is also told the organisation and its transfer destinations' names and descriptions, the number called, the caller's number and name (and, on a call a carrier's core handed over, the number it vouches for), which way the call is going and the trunk it came over, A voice bot is also told what the call went through before it reached the bot: each extension it rang and queue it waited in, with how it ended and for how many seconds. A caller who withheld their number is sent only as withheld."
            }
        }
    }

    /// The setting a stored value names. The table's CHECK keeps anything else out, so a value this does
    /// not know is a row written past the release.
    pub fn from_stored(stored: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|context| context.as_str() == stored)
            .ok_or_else(|| Error::Corrupt {
                what: "voice bot context",
                reason: format!("{stored:?} is not a context this release knows"),
            })
    }
}

/// One setting as a console offers it: the setting and what a bot set to it is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ContextDescription {
    pub context: BotContext,
    /// [`BotContext::sends`], printed as it stands.
    pub sends: &'static str,
}

/// Every setting, in the order a picker lists them, with what each sends: the catalogue a console draws
/// the choice from, so it says nothing about a setting the server did not.
pub fn descriptions() -> Vec<ContextDescription> {
    BotContext::ALL
        .into_iter()
        .map(|context| ContextDescription {
            context,
            sends: context.sends(),
        })
        .collect()
}

/// The context object of a brief, present only for a bot whose setting is not [`BotContext::None`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallContext {
    /// Always [`CONTEXT_VERSION`].
    pub version: u8,
    pub organisation: OrganisationContext,
    /// The number and URI the call was placed to. `full` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub called: Option<CalledContext>,
    /// Who placed the call, or only that they withheld it. `full` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller: Option<CallerContext>,
    /// Which way the call is going, as the flow it entered says. `full` only, and absent for a flow whose
    /// entry block says neither.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<FlowDirection>,
    /// The organisation's trunk the call arrived over. `full` only, and only where the call's source is
    /// exactly one of this organisation's trunks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trunk: Option<TrunkContext>,
    /// Where the bot may hand the caller on: the call's own organisation's transfer destinations, narrowed to
    /// the ones the voice block names, each by name, description and modes. Never a destination's target,
    /// which the PBX keeps. Always present at `organisation` and `full`; empty when there are none.
    pub destinations: Vec<BriefDestination>,
    /// Whether the bot may name any number rather than a destination: the organisation allows it and the
    /// operator does not forbid it.
    pub any_number: bool,
    /// What the call went through before it reached the bot, oldest first: the extensions it rang, the
    /// queues it waited in, each with the port it was left by and how long it lasted. `full` only, and
    /// absent when nothing came before the bot. Added within version 1: optional, and nothing existing
    /// changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<BeforeStep>,
}

/// One thing the call went through before it reached the bot: a [`CallStep`] that was left, as a bot is told
/// it. The steps are the ones the call history answers (`siphon_pbx_flow::path`), so the model is one; only
/// the times differ, as `secs` rather than two timestamps, because a bot asks "how long did it ring" and
/// not "when". [`before_the_bot`] is the one place the conversion is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BeforeStep {
    pub kind: StepKind,
    /// The extension, for a step that rang one; for a ring group or a queue, the one that answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    /// What the step is called in the organisation's directory, when it has a name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The port the block was left by: `no_answer`, `busy`, `unavailable` (an extension that could not be
    /// rung at all, do-not-disturb included), `failover`, and so on; or `answered`, `abandoned`, `ended`.
    pub outcome: String,
    /// How long the call was in the step, in whole seconds, rounded.
    pub secs: u64,
}

/// The steps a call went through before the bot, from the call's steps so far.
///
/// Only a step that was left is one: the one the call is in now is the bot's own, or what the bot is being
/// brought into, and has no outcome to tell. Oldest first, as the steps are.
pub fn before_the_bot(steps: &[CallStep]) -> Vec<BeforeStep> {
    steps
        .iter()
        .filter_map(|step| {
            let (outcome, ended) = (step.outcome.as_ref()?, step.ended_at?);
            let millis = ended.duration_since(step.started_at).as_millis();
            Some(BeforeStep {
                kind: step.kind,
                extension: step.extension.clone(),
                name: step.name.clone(),
                outcome: outcome.clone(),
                secs: u64::try_from((millis.max(0) + 500) / 1000).unwrap_or(u64::MAX),
            })
        })
        .collect()
}

/// Whose call it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationContext {
    pub id: TenantId,
    /// The operator's own identifier for the organisation, `null` until one is set.
    pub external_ref: Option<String>,
    pub name: String,
    /// An IANA time-zone name.
    pub time_zone: String,
    /// The language the organisation's people see until they choose one, `null` until an administrator
    /// chooses it.
    pub locale: Option<Locale>,
}

/// What the call was placed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CalledContext {
    /// The Request-URI's user part, in E.164 where it can be read as such without guessing, otherwise as
    /// delivered. Absent when the Request-URI has no user part.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// `number` as a caller in the organisation's own country says it, the national prefix and the national
    /// number (see [`numbers::national_form`]). Absent unless `number` is E.164 in the country of the
    /// organisation's dialling plan, and absent when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub national: Option<String>,
    /// The Request-URI exactly as it arrived.
    pub uri: String,
    /// The number the call was routed by, in E.164: the number of the organisation (an owned number, or one a
    /// flow claims) that the inbound lookup matched. It differs from `number` when a carrier puts something else
    /// in the Request-URI, a registering trunk's username for one. Absent when the lookup matched no number
    /// (a call that reached the organisation's catch-all by its trunk alone, a call placed by this PBX, a
    /// number with no E.164 form such as an extension). Added within version 1: optional, and `number` and
    /// `uri` are unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routed: Option<String>,
}

/// Who placed the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallerContext {
    /// The user part of the From URI, in E.164 where it reads as one without guessing (the same reading as
    /// [`CalledContext::number`]), otherwise as delivered. Absent when the caller withheld their identity, and
    /// when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// `number` as a caller in the organisation's own country says it, so a bot can read a domestic caller
    /// their own number back the way they know it. Absent unless `number` is E.164 in the country of the
    /// organisation's dialling plan, and always absent for a withheld caller.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub national: Option<String>,
    /// The From display name. Absent when the caller withheld their identity, and when none was sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The number the network vouches for, where it does: the first `P-Asserted-Identity` entry (RFC 3325
    /// §9.1) of a call an S-CSCF handed over on ISC, read into E.164 exactly as `number` is. `number` is the
    /// From, which the caller writes; this is what a bot admitting callers by identity is to go by. Absent on
    /// every call that did not come from a configured S-CSCF with a `P-Served-User`, whatever headers it
    /// carries, when there is no `P-Asserted-Identity`, and always for a withheld caller. Added within
    /// version 1: optional, and `number` is unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asserted: Option<String>,
    pub privacy: CallerPrivacy,
}

/// Whether the caller withheld their identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallerPrivacy {
    /// Nothing asked for it to be withheld.
    None,
    /// The caller withheld their identity, so no number and no name are sent.
    Id,
}

/// One of the organisation's trunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrunkContext {
    pub id: TrunkId,
    pub name: String,
}

/// What the call's own INVITE and flow say, gathered by whoever handles the call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CallFacts {
    /// The Request-URI as it arrived.
    pub request_uri: String,
    /// Its user part, as delivered.
    pub called_number: Option<String>,
    /// The number the inbound lookup matched, in E.164, when it matched one: see [`CalledContext::routed`].
    pub routed_number: Option<String>,
    /// The From URI's user part, empty when it has none.
    pub caller_number: String,
    /// The From display name, empty when none was sent.
    pub caller_name: String,
    /// Whether the caller withheld their identity; see [`withheld`].
    pub caller_withheld: bool,
    /// The user part of the first `P-Asserted-Identity`, as delivered, for a call an S-CSCF handed over on
    /// ISC and for no other: the network's word for who is calling, where [`Self::caller_number`] is the
    /// caller's. `None` for every call that was not handed over by a configured S-CSCF.
    pub asserted_number: Option<String>,
    /// The direction of the flow the call entered.
    pub direction: Option<FlowDirection>,
    /// The web-call token the call came in on, when it did. Unlike the rest of these facts it is about the
    /// call and not the caller, so every bot is told it (see `SessionBrief::web_call`), whatever its context.
    pub web_call: Option<crate::calls::WebCallRef>,
}

/// What the organisation's own settings, and the trunk the call came over, add to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSources {
    pub organisation: OrganisationContext,
    /// How the organisation's people dial, which is what reads a delivered national number into E.164.
    pub dialling_plan: Option<NumberPlan>,
    pub trunk: Option<TrunkContext>,
    /// The organisation's transfer destinations and whether it allows any number, already narrowed to what
    /// the voice block names.
    pub transfer: TransferBrief,
}

/// Whether a caller withheld their identity, from what their INVITE says.
///
/// Withheld when either is true:
///
///   * a `Privacy` header names `id` (RFC 3325 §9.3), `user` or `header` (RFC 3323 §4.2), whatever their
///     case. `session` and `none` say nothing about the caller's identity, and `critical` only qualifies
///     the others;
///   * the From URI is anonymous in the shape RFC 3323 §4.1.1.3 recommends: its user part is `anonymous` or
///     its host is `anonymous.invalid`, whatever their case.
///
/// Either alone is enough: a caller whose network anonymised the From and sent no `Privacy`, and a caller
/// whose From still carries a number beside a `Privacy: id`, have both asked not to be named.
pub fn withheld<'a>(
    privacy: impl IntoIterator<Item = &'a str>,
    from_user: &str,
    from_host: &str,
) -> bool {
    let asked = privacy.into_iter().any(|header| {
        header.split(';').map(str::trim).any(|value| {
            ["id", "user", "header"]
                .iter()
                .any(|withholding| value.eq_ignore_ascii_case(withholding))
        })
    });
    asked
        || from_user.eq_ignore_ascii_case("anonymous")
        || from_host.eq_ignore_ascii_case("anonymous.invalid")
}

/// Whether a call asks to present its caller's identity whatever the caller's line is set to: a `Privacy`
/// header naming `none` (RFC 3323 §4.2, and TS 24.607's temporary presentation mode), whatever its case.
///
/// `none` is the user asking for no privacy, so it overrides an extension's default of withholding
/// (`extensions.withhold_caller_id`) and says nothing of any other header: a request that carries both `id`
/// and `none` asked for contradictory things, and [`withheld`] already reads the `id`, so it withholds.
pub fn presents<'a>(privacy: impl IntoIterator<Item = &'a str>) -> bool {
    privacy.into_iter().any(|header| {
        header
            .split(';')
            .map(str::trim)
            .any(|value| value.eq_ignore_ascii_case("none"))
    })
}

/// The context a bot set to `level` is told, or `None` for a bot set to tell it nothing.
///
/// The one place the level is read, so what each level carries cannot come to differ between the
/// organisation's bots and the operator's.
pub fn build(level: BotContext, facts: &CallFacts, sources: ContextSources) -> Option<CallContext> {
    build_after(level, facts, sources, Vec::new())
}

/// [`build`] for a bot, which is also told what the call went through before it reached the bot
/// (`before`), at `full` and nowhere else: what the call did is part of whose call it is, and a bot told
/// nothing about the caller is told nothing about that either.
pub fn build_after(
    level: BotContext,
    facts: &CallFacts,
    sources: ContextSources,
    before: Vec<BeforeStep>,
) -> Option<CallContext> {
    match level {
        BotContext::None => None,
        BotContext::Organisation => Some(CallContext {
            version: CONTEXT_VERSION,
            organisation: sources.organisation,
            called: None,
            caller: None,
            direction: None,
            trunk: None,
            destinations: sources.transfer.destinations,
            any_number: sources.transfer.any_number,
            before: Vec::new(),
        }),
        BotContext::Full => {
            let plan = sources.dialling_plan.as_ref();
            if plan.is_none() {
                warn_of_a_missing_plan(&MISSING_PLANS, &sources.organisation);
            }
            let caller = if facts.caller_withheld {
                CallerContext {
                    number: None,
                    national: None,
                    display_name: None,
                    asserted: None,
                    privacy: CallerPrivacy::Id,
                }
            } else {
                let (number, national) =
                    numbers::delivered_forms(plan, Some(facts.caller_number.as_str()));
                CallerContext {
                    number,
                    national,
                    display_name: non_empty(&facts.caller_name),
                    asserted: numbers::delivered_forms(plan, facts.asserted_number.as_deref()).0,
                    privacy: CallerPrivacy::None,
                }
            };
            let (called_number, called_national) =
                numbers::delivered_forms(plan, facts.called_number.as_deref());
            Some(CallContext {
                version: CONTEXT_VERSION,
                organisation: sources.organisation,
                called: Some(CalledContext {
                    number: called_number,
                    national: called_national,
                    uri: facts.request_uri.clone(),
                    routed: facts.routed_number.clone(),
                }),
                caller: Some(caller),
                direction: facts.direction,
                trunk: sources.trunk,
                destinations: sources.transfer.destinations,
                any_number: sources.transfer.any_number,
                before,
            })
        }
    }
}

/// The organisations this process has already warned have no dialling plan.
static MISSING_PLANS: MissingPlans = MissingPlans::new();

/// Which organisations have been warned of, so each is warned of once per process rather than on every call a
/// busy organisation's bot answers. At most one entry per organisation, so it stays as small as the deployment.
struct MissingPlans(Mutex<BTreeSet<TenantId>>);

impl MissingPlans {
    const fn new() -> Self {
        Self(Mutex::new(BTreeSet::new()))
    }

    /// Whether `tenant` is being warned of for the first time, noting it if so.
    fn first(&self, tenant: &TenantId) -> bool {
        // A panic elsewhere while the set was held leaves it as it was: still a set of who was warned.
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(tenant.clone())
    }
}

/// Say, once per organisation, that a `full` context was built without the number forms that need a dialling
/// plan. The call is not changed: those fields stay absent, as [`CalledContext::national`] and
/// [`CallerContext::national`] say, and a delivered national number is passed on as delivered.
fn warn_of_a_missing_plan(warned: &MissingPlans, organisation: &OrganisationContext) {
    if warned.first(&organisation.id) {
        tracing::warn!(
            organisation = %organisation.id,
            name = %organisation.name,
            "this organisation has no dialling plan, so a voice bot's call context leaves out the number forms \
             that need one (the national form of the called and calling numbers); set its plan in the \
             organisation's settings or at the operator console. Said once until restart"
        );
    }
}

fn non_empty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// The organisation's own half of a context, and the dialling plan a delivered number is read against.
/// One query, read on the call's path only for a bot whose setting asks for a context.
pub async fn organisation(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<(OrganisationContext, Option<NumberPlan>)> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let row = client
        .query_opt(
            "SELECT name, time_zone, external_ref, default_locale, dialling_plan::text
             FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let locale = row
        .get::<_, Option<String>>(3)
        .map(|code| {
            Locale::parse(&code).ok_or_else(|| Error::Corrupt {
                what: "language",
                reason: format!("{code:?} is not a language this release knows"),
            })
        })
        .transpose()?;
    let plan = row
        .get::<_, Option<String>>(4)
        .map(|json| parse_stored("dialling plan", &json))
        .transpose()?;
    Ok((
        OrganisationContext {
            id: tenant.clone(),
            external_ref: row.get(2),
            name: row.get(0),
            time_zone: row.get(1),
            locale,
        },
        plan,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn organisation() -> OrganisationContext {
        OrganisationContext {
            id: TenantId::new("11111111-1111-4111-8111-111111111111"),
            external_ref: Some("CUST-0042".to_owned()),
            name: "Example Office".to_owned(),
            time_zone: "Europe/Amsterdam".to_owned(),
            locale: Some(Locale::Nl),
        }
    }

    fn sources() -> ContextSources {
        ContextSources {
            organisation: organisation(),
            dialling_plan: Some(NumberPlan {
                country_code: "99".to_owned(),
                national_prefix: "0".to_owned(),
                international_prefix: "00".to_owned(),
                emergency_numbers: Vec::new(),
                premium_prefixes: Vec::new(),
                extension_digits: 6,
            }),
            trunk: Some(TrunkContext {
                id: TrunkId::new("22222222-2222-4222-8222-222222222222"),
                name: "Carrier".to_owned(),
            }),
            transfer: TransferBrief {
                destinations: vec![BriefDestination {
                    name: "support".into(),
                    description: "Problems with something already bought".to_owned(),
                    modes: vec![
                        crate::transfer_destinations::TransferMode::Cold,
                        crate::transfer_destinations::TransferMode::Refer,
                    ],
                }],
                any_number: false,
            },
        }
    }

    fn facts() -> CallFacts {
        CallFacts {
            request_uri: "sip:05550100@pbx.example.com;user=phone".to_owned(),
            called_number: Some("05550100".to_owned()),
            routed_number: None,
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_withheld: false,
            asserted_number: None,
            direction: Some(FlowDirection::Inbound),
            web_call: None,
        }
    }

    fn json(level: BotContext, facts: &CallFacts) -> serde_json::Value {
        serde_json::to_value(build(level, facts, sources())).expect("serialize")
    }

    #[test]
    fn a_bot_set_to_none_is_told_nothing() {
        assert_eq!(build(BotContext::None, &facts(), sources()), None);
    }

    #[test]
    fn organisation_carries_whose_call_it_is_and_nothing_about_the_call() {
        let context = json(BotContext::Organisation, &facts());
        let fields: Vec<&String> = context.as_object().expect("an object").keys().collect();
        assert_eq!(
            fields,
            vec!["any_number", "destinations", "organisation", "version"]
        );
        assert_eq!(context["version"], 1);
        assert_eq!(
            context["organisation"],
            serde_json::json!({
                "id": "11111111-1111-4111-8111-111111111111",
                "external_ref": "CUST-0042",
                "name": "Example Office",
                "time_zone": "Europe/Amsterdam",
                "locale": "nl",
            })
        );
    }

    #[test]
    fn full_carries_the_number_called_who_called_it_the_direction_and_the_trunk() {
        let context = json(BotContext::Full, &facts());
        assert_eq!(
            context,
            serde_json::json!({
                "version": 1,
                "organisation": {
                    "id": "11111111-1111-4111-8111-111111111111",
                    "external_ref": "CUST-0042",
                    "name": "Example Office",
                    "time_zone": "Europe/Amsterdam",
                    "locale": "nl",
                },
                // Read into E.164 through the organisation's own dialling plan.
                // In the organisation's own country, so said the domestic way beside it.
                "called": {
                    "number": "+995550100",
                    "national": "05550100",
                    "uri": "sip:05550100@pbx.example.com;user=phone",
                },
                // In another country, so E.164 alone.
                "caller": { "number": "+15550142", "display_name": "Test Caller", "privacy": "none" },
                "direction": "inbound",
                "trunk": { "id": "22222222-2222-4222-8222-222222222222", "name": "Carrier" },
                "destinations": [{
                    "name": "support",
                    "description": "Problems with something already bought",
                    "modes": ["cold", "refer"],
                }],
                "any_number": false,
            })
        );
    }

    #[test]
    fn both_levels_that_carry_a_context_carry_the_organisations_destinations_and_none_carries_nothing()
     {
        for level in [BotContext::Organisation, BotContext::Full] {
            let context = json(level, &facts());
            assert_eq!(context["destinations"][0]["name"], "support", "{level:?}");
            assert_eq!(context["any_number"], false, "{level:?}");
        }
        // `none` is told nothing, destinations included: the setting governs what the bot is told.
        assert_eq!(build(BotContext::None, &facts(), sources()), None);
    }

    #[test]
    fn a_withheld_caller_is_sent_as_withheld_with_no_number_and_no_name_even_at_full() {
        let withheld = CallFacts {
            caller_withheld: true,
            ..facts()
        };
        let context = json(BotContext::Full, &withheld);
        assert_eq!(context["caller"], serde_json::json!({ "privacy": "id" }));
        let text = context.to_string();
        assert!(!text.contains("+15550142"), "{text}");
        assert!(!text.contains("Test Caller"), "{text}");
        // The control, from the same facts with nothing withheld: the number and the name are sent.
        let open = json(BotContext::Full, &facts());
        assert_eq!(open["caller"]["number"], "+15550142");
        assert_eq!(open["caller"]["display_name"], "Test Caller");
    }

    #[test]
    fn what_the_call_did_not_carry_is_left_out_rather_than_sent_empty() {
        let sparse = CallFacts {
            request_uri: "sip:pbx.example.com".to_owned(),
            called_number: None,
            routed_number: None,
            caller_number: String::new(),
            caller_name: String::new(),
            caller_withheld: false,
            asserted_number: None,
            direction: None,
            web_call: None,
        };
        let context = serde_json::to_value(build(
            BotContext::Full,
            &sparse,
            ContextSources {
                trunk: None,
                ..sources()
            },
        ))
        .expect("serialize");
        assert_eq!(
            context["called"],
            serde_json::json!({ "uri": "sip:pbx.example.com" })
        );
        assert_eq!(context["caller"], serde_json::json!({ "privacy": "none" }));
        assert!(context.get("direction").is_none(), "{context}");
        assert!(context.get("trunk").is_none(), "{context}");
    }

    /// A carrier that delivers to a registering trunk's contact writes the registration's username as the
    /// Request-URI user; the number the lookup matched is a different one, and `called.routed` names it.
    #[test]
    fn called_routed_names_the_matched_number_beside_a_request_uri_user_that_is_a_trunk_username() {
        let delivered_to_a_username = CallFacts {
            request_uri: "sip:trunk-user@node.example.com".to_owned(),
            called_number: Some("trunk-user".to_owned()),
            routed_number: Some("+15550100".to_owned()),
            ..facts()
        };
        let context = json(BotContext::Full, &delivered_to_a_username);
        assert_eq!(context["called"]["routed"], "+15550100");
        // What integrators read today is exactly what it was.
        assert_eq!(context["called"]["number"], "trunk-user");
        assert_eq!(context["called"]["uri"], "sip:trunk-user@node.example.com");
    }

    #[test]
    fn called_routed_is_left_out_when_the_lookup_matched_no_number_beside_a_call_that_matched_one()
    {
        // The control: the same call with a matched number carries the key, so its absence below is the
        // lookup's and not the serialiser's.
        let matched = CallFacts {
            routed_number: Some("+15550100".to_owned()),
            ..facts()
        };
        assert!(
            json(BotContext::Full, &matched)["called"]
                .get("routed")
                .is_some()
        );
        let unmatched = json(BotContext::Full, &facts());
        assert!(unmatched["called"].get("routed").is_none(), "{unmatched}");
        assert!(
            !unmatched.to_string().contains("\"routed\""),
            "neither null nor empty: {unmatched}"
        );
    }

    #[test]
    fn called_routed_is_the_same_value_when_the_request_uri_user_already_is_the_number() {
        let direct = CallFacts {
            request_uri: "sip:+15550100@pbx.example.com;user=phone".to_owned(),
            called_number: Some("+15550100".to_owned()),
            routed_number: Some("+15550100".to_owned()),
            ..facts()
        };
        let context = json(BotContext::Full, &direct);
        assert_eq!(context["called"]["number"], "+15550100");
        assert_eq!(context["called"]["routed"], "+15550100");
    }

    #[test]
    fn called_routed_is_sent_at_full_only() {
        let matched = CallFacts {
            routed_number: Some("+15550100".to_owned()),
            ..facts()
        };
        assert!(
            json(BotContext::Organisation, &matched)
                .get("called")
                .is_none()
        );
        assert!(build(BotContext::None, &matched, sources()).is_none());
    }

    #[test]
    fn a_called_number_that_has_no_e164_form_is_sent_as_delivered() {
        let internal = CallFacts {
            called_number: Some("202".to_owned()),
            ..facts()
        };
        assert_eq!(json(BotContext::Full, &internal)["called"]["number"], "202");
    }

    #[test]
    fn privacy_none_asks_to_present_and_nothing_else_does() {
        for privacy in [
            vec!["none"],
            vec!["NONE"],
            vec!["none;critical"],
            vec!["session", "none"],
        ] {
            assert!(presents(privacy.clone()), "{privacy:?}");
        }
        // The controls: no header, and the values that ask for the opposite or for something else.
        for privacy in [
            vec![],
            vec!["id"],
            vec!["user"],
            vec!["session"],
            vec!["nonexistent"],
        ] {
            assert!(!presents(privacy.clone()), "{privacy:?}");
        }
    }

    #[test]
    fn a_privacy_header_or_an_anonymous_from_withholds_the_caller() {
        for (privacy, user, host) in [
            (vec!["id"], "+15550142", "example.com"),
            (vec!["ID"], "+15550142", "example.com"),
            (vec!["user"], "+15550142", "example.com"),
            (vec!["header; critical"], "+15550142", "example.com"),
            (vec!["none", "id;critical"], "+15550142", "example.com"),
            (vec![], "anonymous", "example.com"),
            (vec![], "Anonymous", "example.com"),
            (vec![], "+15550142", "anonymous.invalid"),
        ] {
            assert!(
                withheld(privacy.clone(), user, host),
                "{privacy:?} {user}@{host}"
            );
        }
        // The controls: nothing asking for it, and the privacy values that say nothing about identity.
        for (privacy, user, host) in [
            (vec![], "+15550142", "example.com"),
            (vec!["none"], "+15550142", "example.com"),
            (vec!["session"], "+15550142", "example.com"),
            (vec!["critical"], "+15550142", "example.com"),
            (vec!["identity"], "+15550142", "example.com"),
        ] {
            assert!(
                !withheld(privacy.clone(), user, host),
                "{privacy:?} {user}@{host}"
            );
        }
    }

    #[test]
    fn the_catalogue_says_what_each_setting_sends_in_the_order_a_picker_lists_them() {
        let listed = descriptions();
        assert_eq!(
            listed.iter().map(|each| each.context).collect::<Vec<_>>(),
            BotContext::ALL.to_vec()
        );
        let sentences: std::collections::BTreeSet<&str> =
            listed.iter().map(|each| each.sends).collect();
        assert_eq!(sentences.len(), 3, "two settings say the same thing");
        // The two disclosures that matter, said where they are true and only there.
        assert!(BotContext::Full.sends().contains("withheld"));
        assert!(
            BotContext::Organisation
                .sends()
                .contains("Nothing about the caller")
        );
        assert!(!BotContext::None.sends().contains("caller's number"));
        assert_eq!(
            serde_json::to_value(listed[2]).expect("serialize"),
            serde_json::json!({ "context": "full", "sends": BotContext::Full.sends() })
        );
    }

    #[test]
    fn a_context_setting_reads_back_what_it_stores_and_nothing_else() {
        for context in BotContext::ALL {
            assert_eq!(
                BotContext::from_stored(context.as_str()).expect("known"),
                context
            );
            assert_eq!(
                serde_json::to_value(context).expect("serialize"),
                context.as_str()
            );
        }
        assert!(BotContext::from_stored("everything").is_err());
        assert_eq!(BotContext::default(), BotContext::None);
    }

    #[test]
    fn a_caller_and_a_number_called_at_home_each_carry_their_national_form() {
        let domestic = CallFacts {
            caller_number: "+995550142".to_owned(),
            ..facts()
        };
        let context = json(BotContext::Full, &domestic);
        assert_eq!(context["caller"]["number"], "+995550142");
        assert_eq!(context["caller"]["national"], "05550142");
        assert_eq!(context["called"]["number"], "+995550100");
        assert_eq!(context["called"]["national"], "05550100");
    }

    #[test]
    fn a_caller_in_another_country_has_no_national_form() {
        let context = json(BotContext::Full, &facts());
        assert_eq!(context["caller"]["number"], "+15550142");
        assert!(context["caller"].get("national").is_none(), "{context}");
        // The positive control: the same call from a caller at home.
        let domestic = CallFacts {
            caller_number: "+995550142".to_owned(),
            ..facts()
        };
        assert_eq!(
            json(BotContext::Full, &domestic)["caller"]["national"],
            "05550142"
        );
    }

    #[test]
    fn a_withheld_caller_at_home_is_sent_no_national_form_either() {
        let withheld = CallFacts {
            caller_number: "+995550142".to_owned(),
            caller_withheld: true,
            ..facts()
        };
        let context = json(BotContext::Full, &withheld);
        assert_eq!(context["caller"], serde_json::json!({ "privacy": "id" }));
        assert!(!context.to_string().contains("5550142"), "{context}");
        // The positive control: the same caller, not withheld, is told in both forms.
        let open = CallFacts {
            caller_withheld: false,
            ..withheld
        };
        assert_eq!(
            json(BotContext::Full, &open)["caller"]["national"],
            "05550142"
        );
    }

    #[test]
    fn a_number_that_is_not_e164_has_no_national_form() {
        let internal = CallFacts {
            called_number: Some("202".to_owned()),
            caller_number: "201".to_owned(),
            ..facts()
        };
        let context = json(BotContext::Full, &internal);
        assert_eq!(context["called"]["number"], "202");
        assert_eq!(context["caller"]["number"], "201");
        assert!(context["called"].get("national").is_none(), "{context}");
        assert!(context["caller"].get("national").is_none(), "{context}");
        // The positive control: numbers at home in E.164 on the same call.
        let domestic = CallFacts {
            caller_number: "+995550142".to_owned(),
            ..facts()
        };
        let context = json(BotContext::Full, &domestic);
        assert_eq!(context["called"]["national"], "05550100");
        assert_eq!(context["caller"]["national"], "05550142");
    }

    #[test]
    fn without_a_dialling_plan_no_number_has_a_national_form() {
        let domestic = CallFacts {
            caller_number: "+995550142".to_owned(),
            called_number: Some("+995550100".to_owned()),
            ..facts()
        };
        let context = serde_json::to_value(build(
            BotContext::Full,
            &domestic,
            ContextSources {
                dialling_plan: None,
                ..sources()
            },
        ))
        .expect("serialize");
        assert_eq!(context["caller"]["number"], "+995550142");
        assert!(context["caller"].get("national").is_none(), "{context}");
        assert!(context["called"].get("national").is_none(), "{context}");
        // The positive control: the same call, with the organisation's plan.
        let context = json(BotContext::Full, &domestic);
        assert_eq!(context["caller"]["national"], "05550142");
        assert_eq!(context["called"]["national"], "05550100");
    }

    /// The warnings emitted on this thread while it is the default subscriber, each as its message and the
    /// organisation it names.
    #[derive(Default)]
    struct Warnings(Mutex<Vec<(String, String)>>);

    #[derive(Default)]
    struct Fields {
        message: String,
        organisation: String,
    }

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            match field.name() {
                "message" => self.message = format!("{value:?}"),
                "organisation" => self.organisation = format!("{value:?}"),
                _ => {}
            }
        }
    }

    /// The subscriber that collects them.
    struct Recorder(std::sync::Arc<Warnings>);

    impl tracing::Subscriber for Recorder {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() == tracing::Level::WARN {
                let mut fields = Fields::default();
                event.record(&mut fields);
                self.0
                    .0
                    .lock()
                    .expect("warnings")
                    .push((fields.message, fields.organisation));
            }
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// The warnings `run` emits.
    fn warnings_of(run: impl FnOnce()) -> Vec<(String, String)> {
        let warnings = std::sync::Arc::new(Warnings::default());
        tracing::subscriber::with_default(Recorder(warnings.clone()), run);
        warnings.0.lock().expect("warnings").clone()
    }

    #[test]
    fn a_full_context_for_an_organisation_with_no_plan_warns_once_naming_it() {
        // Ids no other test uses: which organisations were warned of is the process's, shared by every test.
        let tenant = TenantId::new("33333333-3333-4333-8333-333333333333");
        let next = TenantId::new("44444444-4444-4444-8444-444444444444");
        let without = |id: &TenantId| ContextSources {
            organisation: OrganisationContext {
                id: id.clone(),
                ..organisation()
            },
            dialling_plan: None,
            ..sources()
        };
        let emitted = warnings_of(|| {
            for _ in 0..3 {
                let context = build(BotContext::Full, &facts(), without(&tenant));
                // The call is not changed: the context is built, without the national forms.
                let context = context.expect("a context");
                assert_eq!(context.called.and_then(|called| called.national), None);
            }
        });
        assert_eq!(emitted.len(), 1, "{emitted:?}");
        assert_eq!(emitted[0].1, tenant.as_str());
        assert!(emitted[0].0.contains("no dialling plan"), "{emitted:?}");
        // Another organisation is warned of in its turn, once.
        let emitted = warnings_of(|| {
            build(BotContext::Full, &facts(), without(&next));
            build(BotContext::Full, &facts(), without(&tenant));
            build(BotContext::Full, &facts(), without(&next));
        });
        assert_eq!(emitted.len(), 1, "{emitted:?}");
        assert_eq!(emitted[0].1, next.as_str());
    }

    #[test]
    fn a_context_that_reads_no_number_or_has_a_plan_warns_of_nothing() {
        let tenant = TenantId::new("55555555-5555-4555-8555-555555555555");
        let emitted = warnings_of(|| {
            // With a plan: nothing is missing.
            build(
                BotContext::Full,
                &facts(),
                ContextSources {
                    organisation: OrganisationContext {
                        id: tenant.clone(),
                        ..organisation()
                    },
                    ..sources()
                },
            );
            // Without one, but at a level that sends no number: nothing is left out.
            build(
                BotContext::Organisation,
                &facts(),
                ContextSources {
                    organisation: OrganisationContext {
                        id: tenant.clone(),
                        ..organisation()
                    },
                    dialling_plan: None,
                    ..sources()
                },
            );
        });
        assert!(emitted.is_empty(), "{emitted:?}");
        // The positive control: the same organisation with no plan and a full context is warned of.
        let emitted = warnings_of(|| {
            build(
                BotContext::Full,
                &facts(),
                ContextSources {
                    organisation: OrganisationContext {
                        id: tenant.clone(),
                        ..organisation()
                    },
                    dialling_plan: None,
                    ..sources()
                },
            );
        });
        assert_eq!(emitted.len(), 1, "{emitted:?}");
    }

    #[test]
    fn a_plan_with_no_national_prefix_gives_the_national_number_dialled_whole() {
        let domestic = CallFacts {
            caller_number: "+995550142".to_owned(),
            ..facts()
        };
        let context = serde_json::to_value(build(
            BotContext::Full,
            &domestic,
            ContextSources {
                dialling_plan: Some(NumberPlan {
                    national_prefix: String::new(),
                    ..sources().dialling_plan.expect("a plan")
                }),
                ..sources()
            },
        ))
        .expect("serialize");
        assert_eq!(context["caller"]["national"], "5550142");
    }

    fn caller(delivered: &str) -> serde_json::Value {
        let call = CallFacts {
            caller_number: delivered.to_owned(),
            ..facts()
        };
        json(BotContext::Full, &call)["caller"].clone()
    }

    #[test]
    fn a_carrier_caller_without_its_plus_is_sent_in_e164_with_its_national_form() {
        assert_eq!(caller("995550142")["number"], "+995550142");
        assert_eq!(caller("995550142")["national"], "05550142");
        // The positive control: the same caller delivered with its `+` reads the same.
        assert_eq!(caller("995550142"), caller("+995550142"));
        // And the called number delivered the same way is read the same way, so the two cannot disagree.
        let both_bare = CallFacts {
            called_number: Some("995550100".to_owned()),
            caller_number: "995550142".to_owned(),
            ..facts()
        };
        let context = json(BotContext::Full, &both_bare);
        assert_eq!(context["called"]["number"], "+995550100");
        assert_eq!(context["called"]["national"], "05550100");
        assert_eq!(context["caller"]["number"], "+995550142");
        assert_eq!(context["caller"]["national"], "05550142");
    }

    #[test]
    fn a_caller_with_a_plus_is_sent_as_it_came_with_its_national_form() {
        assert_eq!(
            caller("+995550142"),
            serde_json::json!({
                "number": "+995550142",
                "national": "05550142",
                "display_name": "Test Caller",
                "privacy": "none",
            })
        );
        // The control: a caller abroad keeps its E.164 number and has no national form.
        assert_eq!(caller("+15550142")["number"], "+15550142");
        assert!(caller("+15550142").get("national").is_none());
    }

    #[test]
    fn a_caller_with_the_national_prefix_is_read_into_e164_through_the_plan() {
        assert_eq!(caller("05550142")["number"], "+995550142");
        assert_eq!(caller("05550142")["national"], "05550142");
        // The control: with the international prefix instead, the same caller reads the same.
        assert_eq!(caller("05550142"), caller("00995550142"));
    }

    #[test]
    fn an_extension_caller_is_sent_as_delivered_with_no_national_form() {
        assert_eq!(caller("201")["number"], "201");
        assert!(caller("201").get("national").is_none(), "{}", caller("201"));
        // The positive control: an outside caller on the same call is read and placed at home.
        assert_eq!(caller("995550142")["national"], "05550142");
    }

    #[test]
    fn a_withheld_carrier_caller_is_still_sent_only_as_withheld() {
        let withheld = CallFacts {
            caller_number: "995550142".to_owned(),
            caller_withheld: true,
            ..facts()
        };
        let context = json(BotContext::Full, &withheld);
        assert_eq!(context["caller"], serde_json::json!({ "privacy": "id" }));
        assert!(!context.to_string().contains("5550142"), "{context}");
        // The positive control: the same caller, not withheld, is read into E.164 and told in both forms.
        let open = CallFacts {
            caller_withheld: false,
            ..withheld
        };
        let context = json(BotContext::Full, &open);
        assert_eq!(context["caller"]["number"], "+995550142");
        assert_eq!(context["caller"]["national"], "05550142");
    }

    #[test]
    fn a_handed_over_call_tells_the_bot_the_asserted_number_beside_the_forged_from() {
        let handed_over = CallFacts {
            caller_number: "+15550199".to_owned(),
            asserted_number: Some("+15550142".to_owned()),
            ..facts()
        };
        let caller = json(BotContext::Full, &handed_over)["caller"].clone();
        assert_eq!(caller["asserted"], "+15550142");
        assert_eq!(caller["number"], "+15550199");
        // The control: the same call with nothing asserted carries no key at all, not a null.
        let plain = json(BotContext::Full, &facts())["caller"].clone();
        assert!(plain.get("asserted").is_none(), "{plain}");
        assert_eq!(plain["number"], "+15550142");
    }

    #[test]
    fn the_asserted_number_is_read_into_e164_exactly_as_the_number_is() {
        let handed_over = |asserted: &str| CallFacts {
            asserted_number: Some(asserted.to_owned()),
            ..facts()
        };
        let asserted = |delivered: &str| {
            json(BotContext::Full, &handed_over(delivered))["caller"]["asserted"].clone()
        };
        assert_eq!(asserted("995550142"), caller("995550142")["number"]);
        assert_eq!(asserted("05550142"), caller("05550142")["number"]);
        assert_eq!(asserted("+15550142"), "+15550142");
    }

    #[test]
    fn a_withheld_caller_stays_withheld_even_when_the_network_asserted_a_number() {
        let withheld = CallFacts {
            caller_withheld: true,
            asserted_number: Some("+15550142".to_owned()),
            ..facts()
        };
        let context = json(BotContext::Full, &withheld);
        assert_eq!(context["caller"], serde_json::json!({ "privacy": "id" }));
        assert!(!context.to_string().contains("5550142"), "{context}");
        // The control: not withheld, the same facts tell the asserted number.
        let open = CallFacts {
            caller_withheld: false,
            ..withheld
        };
        assert_eq!(
            json(BotContext::Full, &open)["caller"]["asserted"],
            "+15550142"
        );
    }
    // ── what the call went through before the bot ──────────────────────────────────────────────────────

    fn at(seconds: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_800_000_000 + seconds).expect("timestamp")
    }

    fn a_step(
        kind: StepKind,
        extension: Option<&str>,
        outcome: Option<&str>,
        (from, until): (i64, Option<i64>),
    ) -> CallStep {
        CallStep {
            kind,
            extension: extension.map(str::to_owned),
            name: extension.map(|number| format!("Desk {number}")),
            outcome: outcome.map(str::to_owned),
            started_at: at(from),
            ended_at: until.map(at),
        }
    }

    fn told_before(level: BotContext, before: Vec<BeforeStep>) -> Option<serde_json::Value> {
        build_after(level, &facts(), sources(), before)
            .map(|context| serde_json::to_value(context).expect("serialize"))
    }

    #[test]
    fn a_step_that_was_left_is_told_with_the_port_it_left_by_and_its_seconds_in_order() {
        let steps = vec![
            a_step(
                StepKind::Extension,
                Some("201"),
                Some("no_answer"),
                (0, Some(20)),
            ),
            a_step(
                StepKind::Extension,
                Some("202"),
                Some("unavailable"),
                (20, Some(20)),
            ),
            a_step(StepKind::Queue, None, Some("failover"), (20, Some(95))),
            // The step the call is in: the bot's own, with no outcome to tell.
            a_step(StepKind::VoiceBot, None, None, (95, None)),
        ];
        let before = before_the_bot(&steps);
        assert_eq!(before.len(), 3, "{before:?}");
        let context = told_before(BotContext::Full, before).expect("a context");
        assert_eq!(
            context["before"],
            serde_json::json!([
                { "kind": "extension", "extension": "201", "name": "Desk 201", "outcome": "no_answer", "secs": 20 },
                { "kind": "extension", "extension": "202", "name": "Desk 202", "outcome": "unavailable", "secs": 0 },
                { "kind": "queue", "outcome": "failover", "secs": 75 },
            ])
        );
    }

    #[test]
    fn seconds_are_rounded_to_the_nearest_and_a_clock_that_ran_backwards_is_none() {
        let millis = |from: i64, until: i64| {
            let mut step = a_step(StepKind::Queue, None, Some("failover"), (0, Some(0)));
            step.started_at = jiff::Timestamp::from_millisecond(from).expect("from");
            step.ended_at = Some(jiff::Timestamp::from_millisecond(until).expect("until"));
            before_the_bot(&[step])[0].secs
        };
        assert_eq!(millis(0, 1_499), 1);
        assert_eq!(millis(0, 1_500), 2);
        assert_eq!(millis(5_000, 4_000), 0);
    }

    #[test]
    fn nothing_before_the_bot_leaves_the_field_out_altogether() {
        // Only the step the call is in: nothing was left, so nothing is told.
        let only_the_bot = before_the_bot(&[a_step(StepKind::VoiceBot, None, None, (0, None))]);
        assert!(only_the_bot.is_empty());
        let context = told_before(BotContext::Full, only_the_bot).expect("a context");
        assert!(context.get("before").is_none(), "{context}");
        // The control: one step that was left puts the same key there.
        let one = before_the_bot(&[a_step(
            StepKind::Queue,
            None,
            Some("failover"),
            (0, Some(3)),
        )]);
        assert!(
            told_before(BotContext::Full, one)
                .expect("a context")
                .get("before")
                .is_some()
        );
    }

    #[test]
    fn only_a_bot_set_to_full_is_told_what_came_before_it() {
        let left = before_the_bot(&[a_step(
            StepKind::Extension,
            Some("201"),
            Some("no_answer"),
            (0, Some(20)),
        )]);
        // The positive control: full, given the very same steps, says them.
        assert_eq!(
            told_before(BotContext::Full, left.clone()).expect("a context")["before"][0]["outcome"],
            "no_answer"
        );
        let organisation = told_before(BotContext::Organisation, left.clone()).expect("a context");
        assert!(organisation.get("before").is_none(), "{organisation}");
        assert_eq!(told_before(BotContext::None, left), None);
    }

    #[test]
    fn build_without_steps_is_build_after_with_none() {
        for level in BotContext::ALL {
            assert_eq!(
                build(level, &facts(), sources()),
                build_after(level, &facts(), sources(), Vec::new())
            );
        }
    }
}
