//! Which addresses may use an organisation's web interface, call it and register its phones: the
//! organisation's own allow and deny rules.
//!
//! **A rule can only ever refuse its own organisation's traffic.** It is consulted after a request has been
//! resolved to that organisation by the hostname it was sent to, after a call has been resolved to it by the
//! call resolver, and after a REGISTER's digest has passed under its realm, and nowhere else: it is never rendered into
//! the reverse proxy's configuration, into siphon-sip's machine-wide `security` block, or into any other
//! state every organisation shares. That is what keeps one organisation from shutting another out, which a
//! rule written into shared state could (the lesson of a trunk's address reaching `trusted_cidrs`). The
//! deployment's own rules, which do apply everywhere, are the operator's and live in the proxy.
//!
//! [`decide`] is the whole meaning of a set of rules, and it is pure:
//! - a deny rule that holds the address refuses it, whatever else the rules say;
//! - otherwise, when there are allow rules, only an address one of them holds is allowed;
//! - with no allow rules, every address not denied is allowed, so an organisation with no rules at all is
//!   open to everyone, as it was before rules existed.
//!
//! **A write may not shut out the address making it.** [`add`] and [`remove`] decide the rules as they would
//! stand afterwards against the requester's own address, under a lock on the organisation, and refuse with
//! [`Error::WouldRefuseTheRequester`] rather than leave nobody able to undo it. An operator can always
//! [`clear`] an organisation's rules from the console, which is the way back for an organisation that lost
//! its own address some other way (a new office, a new provider).

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::trunks::SourceNetwork;
use crate::{AccessRuleId, TenantId, is_uuid, time};

/// The most rules one organisation may hold. Generous for an office's networks, and a bound on what the
/// cache keeps of one organisation.
pub const MAX_RULES: usize = 200;

/// The longest note a rule may carry, in characters. The database holds the same limit.
pub const MAX_NOTE_CHARS: usize = 200;

/// How long this process keeps an organisation's rules before reading them again.
///
/// A write on this process forgets the organisation's entry at once, so it counts here immediately. A
/// write on **another** node of the deployment reaches this one when its entry runs out: there is no
/// notification between nodes for these rules, so this is the bound on how long another node may still
/// serve an address that was just denied, or refuse one that was just allowed.
pub const CACHE_LIFETIME: Duration = Duration::from_secs(5);

/// What a rule does with the addresses its network holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleAction {
    /// The network may use the organisation. With any allow rule, only allowed networks may.
    Allow,
    /// The network may not use the organisation, whatever an allow rule says.
    Deny,
}

impl RuleAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    fn parse(stored: &str) -> Result<Self> {
        match stored {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            other => Err(Error::Corrupt {
                what: "access rule",
                reason: format!("{other} is not something a rule does"),
            }),
        }
    }
}

/// One of an organisation's rules, as read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccessRule {
    pub id: AccessRuleId,
    pub action: RuleAction,
    pub network: SourceNetwork,
    pub note: String,
    pub created_at: jiff::Timestamp,
}

/// A rule as an administrator adds it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAccessRule {
    pub action: RuleAction,
    /// A network in CIDR form, or one address.
    pub network: String,
    #[serde(default)]
    pub note: String,
}

/// Whether an address may use the organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    Refused,
}

/// What `rules` make of `address`: deny wins, a non-empty allow list admits only what it holds, and no
/// allow rules admit everyone not denied.
///
/// An IPv4 address written as IPv6 (`::ffff:192.0.2.1`) is read as the IPv4 address it is, so it is
/// compared with IPv4 networks. A rule can never name such a network ([`SourceNetwork`] refuses one), so
/// without this an IPv4 client reaching a dual-stack listener would match no rule at all: allowed past
/// every deny rule.
pub fn decide<'a>(
    rules: impl IntoIterator<Item = (RuleAction, &'a SourceNetwork)>,
    address: IpAddr,
) -> Decision {
    let address = address.to_canonical();
    let mut any_allow = false;
    let mut allowed = false;
    for (action, network) in rules {
        let holds = network.contains(address);
        match action {
            RuleAction::Deny if holds => return Decision::Refused,
            RuleAction::Deny => {}
            RuleAction::Allow => {
                any_allow = true;
                allowed |= holds;
            }
        }
    }
    if !any_allow || allowed {
        Decision::Allowed
    } else {
        Decision::Refused
    }
}

/// What `rules` make of a source nobody could say the address of: refused exactly when there is an allow
/// rule, because an allow list admits only what it is shown to hold, and an address nobody knows is held by
/// none of its networks. A deny rule cannot hold it either, so rules of deny alone admit it, as they admit
/// every address they do not name.
///
/// Reached on the call path only: siphon-sip's handover always names the source a call came from, so this is
/// the answer for a handover that one day does not, settled rather than guessed.
pub fn decide_unplaced<'a>(
    rules: impl IntoIterator<Item = (RuleAction, &'a SourceNetwork)>,
) -> Decision {
    if rules
        .into_iter()
        .any(|(action, _)| action == RuleAction::Allow)
    {
        Decision::Refused
    } else {
        Decision::Allowed
    }
}

/// A network as a rule may name it. Any prefix but zero: the floor a trunk's source networks have exists
/// because those are exclusive across organisations, and an organisation's own rules exclude nobody else.
/// A prefix of zero is refused, because a rule over every address is either nothing (allow) or everything
/// (deny), and neither is what anybody typing one meant.
fn check_network(text: &str) -> Result<SourceNetwork> {
    SourceNetwork::parse_deployment_network(text)
}

fn check_note(note: &str) -> Result<String> {
    let trimmed = note.trim();
    if trimmed.chars().count() > MAX_NOTE_CHARS {
        return Err(Error::Invalid(format!(
            "a rule's note may have at most {MAX_NOTE_CHARS} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "a rule's note is one line of text".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

const COLUMNS: &str = "id::text, action, network::text, note, created_at";

fn from_row(row: &tokio_postgres::Row) -> Result<AccessRule> {
    let network: String = row.get(2);
    Ok(AccessRule {
        id: AccessRuleId::new(row.get::<_, String>(0)),
        action: RuleAction::parse(row.get(1))?,
        network: SourceNetwork::parse_deployment_network(&network).map_err(|error| {
            Error::Corrupt {
                what: "access rule",
                reason: error.to_string(),
            }
        })?,
        note: row.get(3),
        created_at: time::timestamp(row.get::<_, SystemTime>(4))?,
    })
}

async fn rules_of(client: &impl GenericClient, tenant: &TenantId) -> Result<Vec<AccessRule>> {
    let rows = client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM tenant_access_rules WHERE tenant_id = $1::text::uuid
                 ORDER BY action DESC, network, created_at"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// The organisation's rules: deny rules first, then allow rules, each by network.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<AccessRule>> {
    let connection = database.get().await?;
    rules_of(&*connection, tenant).await
}

/// Take the organisation's lock for a change to its rules, so two changes are decided one after the other
/// and each against the rules the other left. `NO KEY UPDATE`, so it does not hold up anything that only
/// references the organisation.
async fn lock_organisation(client: &impl GenericClient, tenant: &TenantId) -> Result<()> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    client
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    Ok(())
}

/// Refuse `rules` when they would refuse `requester`.
fn check_keeps_requester<'a>(
    rules: impl IntoIterator<Item = (RuleAction, &'a SourceNetwork)>,
    requester: IpAddr,
) -> Result<()> {
    match decide(rules, requester) {
        Decision::Allowed => Ok(()),
        Decision::Refused => Err(Error::WouldRefuseTheRequester(requester.to_canonical())),
    }
}

/// Add a rule, unless the rules with it would refuse `requester`, the address the request adding it came
/// from.
pub async fn add(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    rule: &NewAccessRule,
    requester: IpAddr,
) -> Result<AccessRule> {
    let network = check_network(&rule.network)?;
    let note = check_note(&rule.note)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    let existing = rules_of(&transaction, tenant).await?;
    if existing.len() >= MAX_RULES {
        return Err(Error::Invalid(format!(
            "an organisation may have at most {MAX_RULES} access rules"
        )));
    }
    if existing
        .iter()
        .any(|held| held.action == rule.action && held.network == network)
    {
        return Err(Error::Conflict(format!(
            "there is already a rule to {} {network}",
            rule.action.as_str()
        )));
    }
    check_keeps_requester(
        existing
            .iter()
            .map(|held| (held.action, &held.network))
            .chain(std::iter::once((rule.action, &network))),
        requester,
    )?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO tenant_access_rules (tenant_id, action, network, note)
                 VALUES ($1::text::uuid, $2, $3::text::cidr, $4) RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &rule.action.as_str(),
                &network.to_string(),
                &note,
            ],
        )
        .await?;
    let added = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "access-rule.added",
        &format!("{} {network}", rule.action.as_str()),
    )
    .await?;
    transaction.commit().await?;
    Ok(added)
}

/// Remove a rule, unless the rules without it would refuse `requester`. That happens when the requester is
/// allowed by this rule alone and other allow rules remain.
pub async fn remove(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AccessRuleId,
    requester: IpAddr,
) -> Result<()> {
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("access rule"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    let existing = rules_of(&transaction, tenant).await?;
    let removed = existing
        .iter()
        .find(|held| held.id == *id)
        .ok_or(Error::NotFound("access rule"))?;
    check_keeps_requester(
        existing
            .iter()
            .filter(|held| held.id != *id)
            .map(|held| (held.action, &held.network)),
        requester,
    )?;
    transaction
        .execute(
            "DELETE FROM tenant_access_rules WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "access-rule.removed",
        &format!("{} {}", removed.action.as_str(), removed.network),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Remove every rule of the organisation, which leaves it open to every address. How many there were.
///
/// No address is checked: rules that are gone refuse nobody. This is the operator's way back for an
/// organisation that can no longer reach its own settings, recorded in the organisation's own audit log.
pub async fn clear(database: &Database, by: Actor<'_>, tenant: &TenantId) -> Result<u64> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    let removed = transaction
        .execute(
            "DELETE FROM tenant_access_rules WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "access-rule.cleared",
        &format!("{removed} rules"),
    )
    .await?;
    transaction.commit().await?;
    Ok(removed)
}

/// The rules of one organisation as the cache keeps them: only what [`decide`] reads.
type Held = Arc<[(RuleAction, SourceNetwork)]>;

/// This process's copy of each organisation's rules, read on every request to an organisation's hostname.
///
/// An entry lives [`CACHE_LIFETIME`]; a change made through this process forgets its organisation's entry
/// at once ([`AccessRules::forget`]). Entries that ran out are dropped whenever an organisation's rules
/// are read again, so what is kept is bounded by the organisations used within one lifetime, never by
/// every organisation ever served.
#[derive(Debug)]
pub struct AccessRules {
    lifetime: Duration,
    entries: Mutex<HashMap<TenantId, (Instant, Held)>>,
}

impl Default for AccessRules {
    fn default() -> Self {
        Self::with_lifetime(CACHE_LIFETIME)
    }
}

impl AccessRules {
    /// A cache whose entries live `lifetime`.
    pub fn with_lifetime(lifetime: Duration) -> Self {
        Self {
            lifetime,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// What the organisation's rules make of `address`, from this process's copy when it is fresh.
    pub async fn decide(
        &self,
        database: &Database,
        tenant: &TenantId,
        address: IpAddr,
    ) -> Result<Decision> {
        self.decide_source(database, tenant, Some(address)).await
    }

    /// What the organisation's rules make of a source that may not have an address: [`decide`] when it
    /// has one, [`decide_unplaced`] when it has none. The call path's question, because a call's source is
    /// what siphon-sip's handover says it is.
    pub async fn decide_source(
        &self,
        database: &Database,
        tenant: &TenantId,
        address: Option<IpAddr>,
    ) -> Result<Decision> {
        let held = match self.fresh(tenant) {
            Some(held) => held,
            None => {
                let rules = list(database, tenant).await?;
                let held: Held = rules
                    .into_iter()
                    .map(|rule| (rule.action, rule.network))
                    .collect();
                self.keep(tenant, Arc::clone(&held));
                held
            }
        };
        let rules = held.iter().map(|(action, network)| (*action, network));
        Ok(match address {
            Some(address) => decide(rules, address),
            None => decide_unplaced(rules),
        })
    }

    /// Drop this process's copy of the organisation's rules, so the next request reads them again. Every
    /// change made through this process calls it once the change has committed.
    pub fn forget(&self, tenant: &TenantId) {
        self.lock().remove(tenant);
    }

    /// How many organisations' rules this process holds a copy of.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether this process holds no organisation's rules.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn fresh(&self, tenant: &TenantId) -> Option<Held> {
        self.fresh_at(tenant, Instant::now())
    }

    fn keep(&self, tenant: &TenantId, held: Held) {
        self.keep_at(tenant, held, Instant::now());
    }

    /// [`Self::fresh`] as of `now`. Time is passed in so a test decides it, rather than racing the
    /// wall clock on a loaded machine.
    fn fresh_at(&self, tenant: &TenantId, now: Instant) -> Option<Held> {
        let entries = self.lock();
        let (read_at, held) = entries.get(tenant)?;
        (now.saturating_duration_since(*read_at) < self.lifetime).then(|| Arc::clone(held))
    }

    /// [`Self::keep`] as of `now`: drops every entry that ran out by then, and keeps this one.
    fn keep_at(&self, tenant: &TenantId, held: Held, now: Instant) {
        let mut entries = self.lock();
        let lifetime = self.lifetime;
        entries.retain(|_, (read_at, _)| now.saturating_duration_since(*read_at) < lifetime);
        entries.insert(tenant.clone(), (now, held));
    }

    /// The entries, whoever panicked last holding them: each is a copy of what is in the database, so a
    /// half-finished write leaves nothing that matters behind.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<TenantId, (Instant, Held)>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(text: &str) -> SourceNetwork {
        check_network(text).expect("network")
    }

    fn address(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    fn rules(list: &[(RuleAction, &str)]) -> Vec<(RuleAction, SourceNetwork)> {
        list.iter()
            .map(|(action, text)| (*action, network(text)))
            .collect()
    }

    fn decide_with(list: &[(RuleAction, SourceNetwork)], text: &str) -> Decision {
        decide(
            list.iter().map(|(action, network)| (*action, network)),
            address(text),
        )
    }

    #[test]
    fn no_rules_allow_every_address() {
        assert_eq!(decide_with(&[], "198.51.100.7"), Decision::Allowed);
        assert_eq!(decide_with(&[], "2001:db8::1"), Decision::Allowed);
    }

    #[test]
    fn a_deny_rule_refuses_what_it_holds_and_nothing_else() {
        let held = rules(&[(RuleAction::Deny, "198.51.100.0/24")]);
        assert_eq!(decide_with(&held, "198.51.100.7"), Decision::Refused);
        // The positive control: an address outside it is served.
        assert_eq!(decide_with(&held, "203.0.113.7"), Decision::Allowed);
    }

    #[test]
    fn an_allow_list_admits_only_the_networks_it_names() {
        let held = rules(&[
            (RuleAction::Allow, "192.0.2.0/24"),
            (RuleAction::Allow, "2001:db8::/32"),
        ]);
        assert_eq!(decide_with(&held, "192.0.2.10"), Decision::Allowed);
        assert_eq!(decide_with(&held, "2001:db8::5"), Decision::Allowed);
        assert_eq!(decide_with(&held, "203.0.113.7"), Decision::Refused);
        assert_eq!(decide_with(&held, "2001:db9::5"), Decision::Refused);
    }

    #[test]
    fn deny_wins_over_an_allow_that_holds_the_same_address() {
        let held = rules(&[
            (RuleAction::Allow, "192.0.2.0/24"),
            (RuleAction::Deny, "192.0.2.66"),
        ]);
        assert_eq!(decide_with(&held, "192.0.2.66"), Decision::Refused);
        // The positive control: the rest of the allowed network is still served.
        assert_eq!(decide_with(&held, "192.0.2.65"), Decision::Allowed);
        // And the order the rules come in decides nothing.
        let reversed: Vec<_> = held.iter().rev().cloned().collect();
        assert_eq!(decide_with(&reversed, "192.0.2.66"), Decision::Refused);
    }

    #[test]
    fn an_ipv4_address_written_as_ipv6_is_held_by_an_ipv4_rule() {
        let held = rules(&[(RuleAction::Deny, "198.51.100.0/24")]);
        assert_eq!(decide_with(&held, "::ffff:198.51.100.7"), Decision::Refused);
        let allowed = rules(&[(RuleAction::Allow, "192.0.2.0/24")]);
        assert_eq!(decide_with(&allowed, "::ffff:192.0.2.1"), Decision::Allowed);
        assert_eq!(
            decide_with(&allowed, "::ffff:203.0.113.1"),
            Decision::Refused
        );
    }

    #[test]
    fn a_source_with_no_address_is_refused_only_by_an_allow_list() {
        let none: Vec<(RuleAction, SourceNetwork)> = Vec::new();
        let unplaced = |list: &[(RuleAction, SourceNetwork)]| {
            decide_unplaced(list.iter().map(|(action, network)| (*action, network)))
        };
        assert_eq!(unplaced(&none), Decision::Allowed);
        assert_eq!(
            unplaced(&rules(&[(RuleAction::Deny, "198.51.100.0/24")])),
            Decision::Allowed
        );
        assert_eq!(
            unplaced(&rules(&[
                (RuleAction::Deny, "198.51.100.0/24"),
                (RuleAction::Allow, "192.0.2.0/24"),
            ])),
            Decision::Refused
        );
    }

    #[test]
    fn a_rule_over_every_address_or_into_the_ipv4_mapped_range_is_refused() {
        for refused in [
            "0.0.0.0/0",
            "::/0",
            "::ffff:0:0/96",
            "198.51.100.7/24",
            "nonsense",
        ] {
            assert!(check_network(refused).is_err(), "{refused}");
        }
        // The positive control: ordinary networks and single addresses are taken.
        for taken in [
            "198.51.100.0/24",
            "203.0.113.9",
            "2001:db8::/48",
            "198.51.100.128/25",
        ] {
            assert!(check_network(taken).is_ok(), "{taken}");
        }
    }

    #[test]
    fn a_note_is_one_line_of_at_most_its_length() {
        assert_eq!(check_note("  head office  ").expect("note"), "head office");
        assert!(check_note("two\nlines").is_err());
        assert!(check_note(&"x".repeat(MAX_NOTE_CHARS + 1)).is_err());
        assert!(check_note(&"x".repeat(MAX_NOTE_CHARS)).is_ok());
    }

    #[test]
    fn a_write_that_would_refuse_the_requester_is_refused_and_one_that_keeps_it_is_not() {
        let requester = address("192.0.2.10");
        let elsewhere = network("203.0.113.0/24");
        let own = network("192.0.2.0/24");
        assert!(matches!(
            check_keeps_requester([(RuleAction::Allow, &elsewhere)], requester),
            Err(Error::WouldRefuseTheRequester(_))
        ));
        assert!(matches!(
            check_keeps_requester([(RuleAction::Deny, &own)], requester),
            Err(Error::WouldRefuseTheRequester(_))
        ));
        assert!(
            check_keeps_requester(
                [(RuleAction::Allow, &elsewhere), (RuleAction::Allow, &own)],
                requester
            )
            .is_ok()
        );
        assert!(check_keeps_requester([(RuleAction::Deny, &elsewhere)], requester).is_ok());
    }

    #[test]
    fn the_cache_keeps_only_the_organisations_read_within_one_lifetime() {
        // Time is given, not read: on a loaded machine fifty inserts can outlast a short lifetime, and the
        // first entries would run out before they were counted.
        let lifetime = Duration::from_millis(20);
        let cache = AccessRules::with_lifetime(lifetime);
        let held: Held = Arc::from(Vec::new());
        let start = Instant::now();
        for index in 0..50 {
            cache.keep_at(
                &TenantId::new(format!("tenant-{index}")),
                Arc::clone(&held),
                start,
            );
        }
        assert_eq!(cache.len(), 50);
        // Within its lifetime an entry is served; the moment the lifetime has passed it is not.
        assert!(
            cache
                .fresh_at(&TenantId::new("tenant-1"), start + lifetime / 2)
                .is_some()
        );
        let later = start + lifetime * 2;
        assert!(cache.fresh_at(&TenantId::new("tenant-1"), later).is_none());
        // Back to baseline: one read after every entry ran out drops them all but its own.
        cache.keep_at(&TenantId::new("tenant-new"), held, later);
        assert_eq!(cache.len(), 1);
        cache.forget(&TenantId::new("tenant-new"));
        assert!(cache.is_empty());
    }
}
