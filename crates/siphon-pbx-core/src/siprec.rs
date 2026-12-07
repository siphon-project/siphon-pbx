//! Recording calls another PBX sends us (SIPREC, RFC 7866): which organisation a recording session belongs
//! to, whether it is taken, and who may change that.
//!
//! **A session is attributed by the Request-URI host it was sent to**, the organisation's SIP domain, the same
//! way an extension of that organisation is reached. It is taken only when that organisation has switched
//! SIPREC on **and** the session comes from a network listed for it. An empty list refuses every session:
//! keeping the audio of somebody else's calls is something an organisation asks for, never something a
//! stranger who knows its domain can start ([`decide`]).
//!
//! **Who may change it** is the operator's call ([`DeploymentView::organisations_may_manage_their_own`]):
//! the operator can always set an organisation's settings, and an organisation's administrators can set
//! their own only while the operator lets them. Off by default.

use std::net::IpAddr;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::hostnames::Hostname;
use crate::operators::SessionOperator;
use crate::trunks::SourceNetwork;
use crate::{TenantId, is_uuid, tenants, time};

/// The most networks one organisation may list. Generous for the recording clients of one PBX or SBC
/// cluster, and a bound on what one decision reads.
pub const MAX_SOURCES: usize = 50;

/// The longest note a network may carry, in characters. The database holds the same limit.
pub const MAX_NOTE_CHARS: usize = 200;

/// The operator's say over SIPREC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentView {
    /// Whether an organisation's administrators may switch SIPREC on and edit its networks themselves.
    /// While false only the operator can.
    pub organisations_may_manage_their_own: bool,
}

/// A network an organisation's recording client may send from, as read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Source {
    pub network: SourceNetwork,
    pub note: String,
    pub created_at: jiff::Timestamp,
}

/// An organisation's SIPREC settings, with whether it may change them itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationView {
    pub enabled: bool,
    pub sources: Vec<Source>,
    pub organisations_may_manage_their_own: bool,
}

/// A network as an administrator lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewSource {
    /// A network in CIDR form, or one address.
    pub network: String,
    #[serde(default)]
    pub note: String,
}

/// An organisation's settings as written: the whole of them, so the networks given replace the ones there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganisationSettings {
    pub enabled: bool,
    #[serde(default)]
    pub sources: Vec<NewSource>,
}

/// Why a recording session is refused, each with the SIP final response it is answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No organisation has the SIP domain the session was sent to.
    UnknownDomain,
    /// The organisation is disabled.
    OrganisationDisabled,
    /// The organisation has not switched SIPREC on.
    NotEnabled,
    /// The session came from no network the organisation listed, or it listed none.
    SourceNotListed,
}

impl Refusal {
    /// The SIP status code the session is refused with: 404 for a domain nobody has, 403 otherwise.
    pub fn code(self) -> u16 {
        match self {
            Self::UnknownDomain => 404,
            Self::OrganisationDisabled | Self::NotEnabled | Self::SourceNotListed => 403,
        }
    }

    /// The reason phrase, which says nothing about the organisation beyond what the client sent.
    pub fn reason(self) -> &'static str {
        match self {
            Self::UnknownDomain => "Not Found",
            Self::OrganisationDisabled | Self::NotEnabled => "Recording Not Enabled",
            Self::SourceNotListed => "Source Not Allowed",
        }
    }

    /// What the log says, naming the cause.
    pub fn describe(self) -> &'static str {
        match self {
            Self::UnknownDomain => "no organisation has the SIP domain the session was sent to",
            Self::OrganisationDisabled => "the organisation is disabled",
            Self::NotEnabled => "the organisation has not switched SIPREC recording on",
            Self::SourceNotListed => {
                "the session came from no network the organisation lists for recording"
            }
        }
    }
}

/// What a recording session gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Record it for this organisation.
    Accept { tenant: TenantId },
    /// Answer it with `code` and record nothing.
    Refuse { code: u16, reason: Refusal },
}

impl Decision {
    fn refuse(reason: Refusal) -> Self {
        Self::Refuse {
            code: reason.code(),
            reason,
        }
    }
}

/// Decide a recording session sent to `domain` (the Request-URI host) from `source` (the client's own
/// address). An IPv4 address written as IPv6 is read as the IPv4 address it is.
///
/// This is the decision for a session that names an organisation's domain. A session sent to the PBX's own
/// address is attributed by its participants' numbers instead ([`attribute`]), and each organisation that
/// owns one is then asked [`refusal_of`] the same question this asks of the domain's organisation.
pub async fn decide(database: &Database, domain: &str, source: IpAddr) -> Result<Decision> {
    let Some(tenant) = tenant_of_domain(database, domain).await? else {
        return Ok(Decision::refuse(Refusal::UnknownDomain));
    };
    Ok(match refusal_of(database, &tenant, source).await? {
        Some(reason) => Decision::refuse(reason),
        None => Decision::Accept { tenant },
    })
}

/// The organisation whose SIP domain `domain` is, if any. An address, or a name nobody has, is none.
async fn tenant_of_domain(database: &Database, domain: &str) -> Result<Option<TenantId>> {
    let Ok(hostname) = Hostname::parse(domain) else {
        return Ok(None);
    };
    tenants::with_sip_domain(database, &hostname).await
}

/// Why `tenant` does not take a recording session from `source`: it is disabled, has not switched SIPREC on,
/// or lists no network the source is in. `None` is an organisation that takes it, before the deployment's
/// country and network rules and the organisation's access rules, which the caller applies.
pub async fn refusal_of(
    database: &Database,
    tenant: &TenantId,
    source: IpAddr,
) -> Result<Option<Refusal>> {
    if tenants::is_disabled(database, tenant).await? {
        return Ok(Some(Refusal::OrganisationDisabled));
    }
    let connection = database.get().await?;
    if !enabled(&*connection, tenant).await? {
        return Ok(Some(Refusal::NotEnabled));
    }
    let source = source.to_canonical();
    let listed = sources_of(&*connection, tenant)
        .await?
        .iter()
        .any(|listed| listed.network.contains(source));
    Ok((!listed).then_some(Refusal::SourceNotListed))
}

/// The shortest IPv4 prefix a recording source is exempted from siphon-sip's abuse controls at.
const EXEMPT_IPV4_PREFIX: u8 = 24;
/// The shortest IPv6 prefix a recording source is exempted from siphon-sip's abuse controls at.
const EXEMPT_IPV6_PREFIX: u8 = 48;

/// The recording source networks siphon-sip's abuse controls exempt, as CIDRs, for rendering into
/// `security.trusted_cidrs` beside the trunk networks.
///
/// A recording client (an SBC) sends sessions and keep-alives from one address, which a per-source rate
/// limit counts and bans for ten minutes, silently dropping every recording. The exemption holds for the
/// whole machine, so only the networks of organisations that are enabled and have SIPREC on count, and
/// only the ones narrow enough to be a client's own edge (see `exempt_only`).
pub async fn exempt_networks(database: &Database) -> Result<Vec<String>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT DISTINCT tenant_siprec_sources.network::text
             FROM tenant_siprec_sources
             JOIN tenant_siprec ON tenant_siprec.tenant_id = tenant_siprec_sources.tenant_id
             JOIN tenants ON tenants.id = tenant_siprec_sources.tenant_id
             WHERE tenant_siprec.enabled AND tenants.disabled_at IS NULL
             ORDER BY 1",
            &[],
        )
        .await?;
    Ok(exempt_only(rows.iter().map(|row| row.get(0)).collect()))
}

/// Of the networks `stored` as written, the ones narrow enough to exempt: an IPv4 `/24` or longer, an IPv6
/// `/48` or longer. A wider one is skipped with a warning, and one that does not parse is skipped loudly.
pub(crate) fn exempt_only(stored: Vec<String>) -> Vec<String> {
    stored
        .into_iter()
        .filter(|text| match SourceNetwork::parse(text) {
            Ok(network) => {
                let shortest = if network.is_ipv4() {
                    EXEMPT_IPV4_PREFIX
                } else {
                    EXEMPT_IPV6_PREFIX
                };
                let narrow = network.prefix() >= shortest;
                if !narrow {
                    tracing::warn!(
                        network = %text,
                        "a SIPREC source network is too wide to exempt from the abuse controls; it is not exempted"
                    );
                }
                narrow
            }
            Err(error) => {
                tracing::error!(network = %text, %error, "a stored SIPREC source network does not parse; it is not exempted");
                false
            }
        })
        .collect()
}

/// An organisation that owns a number a participant carries, with the number that selected it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberMatch {
    pub tenant: TenantId,
    /// The participant's number as the metadata wrote it (a leading `+` and all).
    pub number: String,
}

/// Which organisations a recording session may belong to, before any of them is asked whether it takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attribution {
    /// The Request-URI host is an organisation's SIP domain: that organisation and no other, whatever the
    /// participants' numbers say.
    Domain(TenantId),
    /// No organisation has that host (an address, or a name nobody has): the organisations that own a number a
    /// participant carries, one entry each in the order their numbers are listed. Empty when none does.
    Numbers(Vec<NumberMatch>),
}

/// Attribute a recording session sent to `domain` whose participants carry `numbers` (the user part of a
/// `sip:` or `sips:` address, or the number of a `tel:` one). A number is matched as `canonical_number`
/// reads it, so `+15550100` and `15550100` are one, and against the organisation's own numbers, a number
/// named on its own or one inside a block (`numbers::owner`). An organisation that owns several of them is
/// listed once, under the first.
pub async fn attribute(
    database: &Database,
    domain: &str,
    numbers: &[String],
) -> Result<Attribution> {
    if let Some(tenant) = tenant_of_domain(database, domain).await? {
        return Ok(Attribution::Domain(tenant));
    }
    let connection = database.get().await?;
    let mut matched: Vec<NumberMatch> = Vec::new();
    let mut looked_up: Vec<String> = Vec::new();
    for number in numbers {
        let canonical = crate::flows::canonical_number(number.trim());
        if canonical.is_empty() || looked_up.contains(&canonical) {
            continue;
        }
        looked_up.push(canonical.clone());
        if let Some(tenant) = crate::numbers::owner(&*connection, &canonical).await?
            && !matched.iter().any(|held| held.tenant == tenant)
        {
            matched.push(NumberMatch {
                tenant,
                number: number.trim().to_owned(),
            });
        }
    }
    Ok(Attribution::Numbers(matched))
}

/// The operator's settings.
pub async fn deployment(client: &impl GenericClient) -> Result<DeploymentView> {
    let row = client
        .query_one(
            "SELECT organisations_may_manage_their_own FROM deployment_siprec",
            &[],
        )
        .await?;
    Ok(DeploymentView {
        organisations_may_manage_their_own: row.get(0),
    })
}

/// Let organisations manage their own SIPREC settings, or stop them. Stopping them leaves what they set in
/// force: it is the right to change it that goes, not the settings.
pub async fn set_deployment(
    database: &Database,
    by: &SessionOperator,
    organisations_may_manage_their_own: bool,
) -> Result<DeploymentView> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let before: bool = transaction
        .query_one(
            "SELECT organisations_may_manage_their_own FROM deployment_siprec FOR UPDATE",
            &[],
        )
        .await?
        .get(0);
    if before != organisations_may_manage_their_own {
        transaction
            .execute(
                "UPDATE deployment_siprec
                 SET organisations_may_manage_their_own = $1, updated_at = now()",
                &[&organisations_may_manage_their_own],
            )
            .await?;
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_siprec.organisations_may_manage_their_own",
            if organisations_may_manage_their_own {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(DeploymentView {
        organisations_may_manage_their_own,
    })
}

/// An organisation's settings.
pub async fn organisation(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<OrganisationView> {
    let deployment = deployment(client).await?;
    Ok(OrganisationView {
        enabled: enabled(client, tenant).await?,
        sources: sources_of(client, tenant).await?,
        organisations_may_manage_their_own: deployment.organisations_may_manage_their_own,
    })
}

/// Write an organisation's settings, replacing its networks with the ones given. An organisation's own
/// administrator is refused while the operator does not let organisations manage their own; the operator
/// never is.
pub async fn set_organisation(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &OrganisationSettings,
) -> Result<OrganisationView> {
    let sources = check_sources(&settings.sources)?;
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let allowed: bool = transaction
        .query_one(
            "SELECT organisations_may_manage_their_own FROM deployment_siprec FOR SHARE",
            &[],
        )
        .await?
        .get(0);
    if matches!(by, Actor::User(_)) && !allowed {
        return Err(Error::Conflict(
            "the operator does not let organisations manage their own SIPREC recording; ask the operator to change it"
                .to_owned(),
        ));
    }
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    transaction
        .execute(
            "INSERT INTO tenant_siprec (tenant_id, enabled) VALUES ($1::text::uuid, $2)
             ON CONFLICT (tenant_id) DO UPDATE SET enabled = EXCLUDED.enabled, updated_at = now()",
            &[&tenant.as_str(), &settings.enabled],
        )
        .await?;
    transaction
        .execute(
            "DELETE FROM tenant_siprec_sources WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    for (network, note) in &sources {
        transaction
            .execute(
                "INSERT INTO tenant_siprec_sources (tenant_id, network, note)
                 VALUES ($1::text::uuid, $2::text::cidr, $3)",
                &[&tenant.as_str(), &network.to_string(), note],
            )
            .await?;
    }
    let listed = sources
        .iter()
        .map(|(network, _)| network.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "siprec.changed",
        &format!(
            "{}; networks: {}",
            if settings.enabled { "on" } else { "off" },
            if listed.is_empty() { "none" } else { &listed }
        ),
    )
    .await?;
    let view = organisation(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(view)
}

/// Parse and check the networks given, refusing the whole write on the first fault. The same floor as a
/// trunk's source networks (`/16` for IPv4, `/32` for IPv6): a recording client is a few known hosts, and a
/// wider network would take recordings from addresses nobody named.
fn check_sources(given: &[NewSource]) -> Result<Vec<(SourceNetwork, String)>> {
    if given.len() > MAX_SOURCES {
        return Err(Error::Invalid(format!(
            "an organisation may list at most {MAX_SOURCES} recording networks"
        )));
    }
    let mut checked: Vec<(SourceNetwork, String)> = Vec::with_capacity(given.len());
    for source in given {
        let network = SourceNetwork::parse(&source.network)?;
        if checked.iter().any(|(held, _)| *held == network) {
            return Err(Error::Invalid(format!("{network} is listed twice")));
        }
        let note = source.note.trim();
        if note.chars().count() > MAX_NOTE_CHARS {
            return Err(Error::Invalid(format!(
                "a recording network's note may have at most {MAX_NOTE_CHARS} characters"
            )));
        }
        if note.chars().any(char::is_control) {
            return Err(Error::Invalid(
                "a recording network's note is one line of text".to_owned(),
            ));
        }
        checked.push((network, note.to_owned()));
    }
    Ok(checked)
}

async fn enabled(client: &impl GenericClient, tenant: &TenantId) -> Result<bool> {
    if !is_uuid(tenant.as_str()) {
        return Ok(false);
    }
    Ok(client
        .query_opt(
            "SELECT enabled FROM tenant_siprec WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .is_some_and(|row| row.get(0)))
}

async fn sources_of(client: &impl GenericClient, tenant: &TenantId) -> Result<Vec<Source>> {
    if !is_uuid(tenant.as_str()) {
        return Ok(Vec::new());
    }
    let rows = client
        .query(
            "SELECT network::text, note, created_at FROM tenant_siprec_sources
             WHERE tenant_id = $1::text::uuid ORDER BY network",
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let network: String = row.get(0);
            Ok(Source {
                network: SourceNetwork::parse(&network).map_err(|error| Error::Corrupt {
                    what: "SIPREC recording network",
                    reason: error.to_string(),
                })?,
                note: row.get(1),
                created_at: time::timestamp(row.get::<_, SystemTime>(2))?,
            })
        })
        .collect()
}

/// One participant of a recording session, as siphon-sip's `recording_session` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Participant {
    pub participant_id: String,
    pub aor: String,
    pub name: Option<String>,
}

/// Every participant of `metadata` (siphon-sip's `recording_session` shape) that names somebody, in the order
/// listed, read as [`tidy`] shows them.
pub fn participants(metadata: &serde_json::Value) -> Vec<Participant> {
    metadata
        .get("participants")
        .and_then(serde_json::Value::as_array)
        .map(|listed| listed.iter().filter_map(participant).collect())
        .unwrap_or_default()
}

/// The two participants a two-party recording is of: the one on the recording's left channel and the one on
/// its right.
///
/// siphon-sip writes a stereo recording with the stream the **first** `participantstreamassoc` sends on the
/// left (RFC 7866 metadata, `participant_stream` in its `recording_session`), so that participant is `left`,
/// and the next participant sending something else is `right`. A session with no associations falls back to
/// the order the participants are listed in, as siphon-sip falls back to the stream order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sides {
    pub left: Option<Participant>,
    pub right: Option<Participant>,
}

/// The participants of `metadata` (siphon-sip's `recording_session` shape), by side.
pub fn sides(metadata: &serde_json::Value) -> Sides {
    let participants = participants(metadata);
    let by_id = |id: &str| {
        participants
            .iter()
            .find(|participant| participant.participant_id == id)
            .cloned()
    };
    let senders: Vec<&str> = metadata
        .get("participant_stream")
        .and_then(serde_json::Value::as_array)
        .map(|associations| {
            associations
                .iter()
                .filter(|association| {
                    association
                        .get("send")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|send| !send.is_empty())
                })
                .filter_map(|association| {
                    association
                        .get("participant_id")
                        .and_then(serde_json::Value::as_str)
                })
                .collect()
        })
        .unwrap_or_default();
    let left = senders
        .first()
        .and_then(|id| by_id(id))
        .or_else(|| participants.first().cloned());
    let left_id = left.as_ref().map(|left| left.participant_id.clone());
    let right = senders
        .iter()
        .filter(|id| Some(**id) != left_id.as_deref())
        .find_map(|id| by_id(id))
        .or_else(|| {
            participants
                .iter()
                .find(|participant| Some(&participant.participant_id) != left_id.as_ref())
                .cloned()
        });
    Sides { left, right }
}

/// One participant of the metadata, read leniently, or `None` for one that names nobody.
///
/// RFC 7865 gives `nameID aor` as a bare URI, but a recording client that writes a name-addr there
/// (`"Alice" <sip:alice@example.com>`) still names a party: its URI is the address, and its display name
/// stands in for a `name` the client left out. A participant with neither an address nor a name says nothing
/// about who took part, so it is not one.
fn participant(value: &serde_json::Value) -> Option<Participant> {
    let participant_id = value.get("participant_id")?.as_str()?.to_owned();
    let (display, uri) = crate::name_addr::split(
        value
            .get("aor")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
    );
    let name = value
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| (!display.is_empty()).then_some(display));
    let aor = uri.trim().to_owned();
    if aor.is_empty() && name.is_none() {
        return None;
    }
    Some(Participant {
        participant_id,
        aor,
        name,
    })
}

/// `metadata` with its participants as [`sides`] reads them: each address a bare URI, a display name standing
/// in for a missing name, and a participant naming nobody left out. Every other field is kept as the recording
/// client sent it. What a recording session's call shows and lists, so a client's sloppy metadata reads the
/// same as a careful one's, for a session stored before this reading too.
pub fn tidy(mut metadata: serde_json::Value) -> serde_json::Value {
    if let Some(listed) = metadata
        .get_mut("participants")
        .and_then(serde_json::Value::as_array_mut)
    {
        listed.retain_mut(|value| match participant(value) {
            Some(read) => {
                if let Some(object) = value.as_object_mut() {
                    object.insert("aor".to_owned(), serde_json::Value::String(read.aor));
                    object.insert(
                        "name".to_owned(),
                        read.name
                            .map_or(serde_json::Value::Null, serde_json::Value::String),
                    );
                }
                true
            }
            None => false,
        });
    }
    metadata
}

/// The `siprec` block of a recording upload's metadata: who took part, which side of the recording each is
/// on, and the streams. Additive to the metadata's version 1.
pub fn delivered(metadata: &serde_json::Value) -> serde_json::Value {
    let Sides { left, right } = sides(metadata);
    let side_of = |id: &str| {
        if left.as_ref().is_some_and(|left| left.participant_id == id) {
            Some("left")
        } else if right
            .as_ref()
            .is_some_and(|right| right.participant_id == id)
        {
            Some("right")
        } else {
            None
        }
    };
    let participants: Vec<serde_json::Value> = metadata
        .get("participants")
        .and_then(serde_json::Value::as_array)
        .map(|listed| {
            listed
                .iter()
                .filter_map(participant)
                .map(|participant| {
                    serde_json::json!({
                        "participant_id": participant.participant_id,
                        "aor": participant.aor,
                        "name": participant.name,
                        "side": side_of(&participant.participant_id),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    serde_json::json!({
        "session_id": metadata.get("session_id"),
        "participants": participants,
        "streams": metadata.get("streams").cloned().unwrap_or_else(|| serde_json::json!([])),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(network: &str) -> NewSource {
        NewSource {
            network: network.to_owned(),
            note: String::new(),
        }
    }

    #[test]
    fn a_recording_source_is_exempted_only_when_it_is_narrow() {
        let kept = exempt_only(
            [
                "198.51.100.0/24",
                "192.0.2.7/32",
                "2001:db8::/48",
                "2001:db8::1/128",
            ]
            .map(str::to_owned)
            .to_vec(),
        );
        assert_eq!(
            kept,
            [
                "198.51.100.0/24",
                "192.0.2.7/32",
                "2001:db8::/48",
                "2001:db8::1/128"
            ]
        );
        let dropped = exempt_only(
            [
                "198.51.0.0/16",
                "198.51.100.0/23",
                "2001:db8::/32",
                "garbage",
            ]
            .map(str::to_owned)
            .to_vec(),
        );
        assert!(dropped.is_empty(), "{dropped:?}");
    }

    #[test]
    fn a_refusal_for_a_domain_nobody_has_is_not_found_and_every_other_is_forbidden() {
        assert_eq!(Refusal::UnknownDomain.code(), 404);
        for refusal in [
            Refusal::OrganisationDisabled,
            Refusal::NotEnabled,
            Refusal::SourceNotListed,
        ] {
            assert_eq!(refusal.code(), 403, "{refusal:?}");
        }
    }

    #[test]
    fn networks_are_checked_as_a_trunks_are() {
        assert!(check_sources(&[source("198.51.100.0/24"), source("192.0.2.7")]).is_ok());
        for refused in [
            "",
            "not a network",
            "198.51.100.1/24",
            "10.0.0.0/8",
            "0.0.0.0/0",
        ] {
            assert!(
                matches!(check_sources(&[source(refused)]), Err(Error::Invalid(_))),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn a_network_listed_twice_is_refused() {
        assert!(matches!(
            check_sources(&[source("192.0.2.0/24"), source("192.0.2.0/24")]),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn more_networks_than_the_limit_are_refused_and_the_limit_itself_is_not() {
        let at_limit: Vec<NewSource> = (0..MAX_SOURCES)
            .map(|index| source(&format!("192.0.2.{index}")))
            .collect();
        assert!(check_sources(&at_limit).is_ok());
        let over: Vec<NewSource> = (0..=MAX_SOURCES)
            .map(|index| source(&format!("192.0.2.{index}")))
            .collect();
        assert!(matches!(check_sources(&over), Err(Error::Invalid(_))));
    }

    #[test]
    fn a_note_on_more_than_one_line_is_refused() {
        let mut given = source("192.0.2.0/24");
        given.note = "first\nsecond".to_owned();
        assert!(matches!(check_sources(&[given]), Err(Error::Invalid(_))));
    }

    /// The shape siphon-sip 1.16.0 offers a session and reports its end in (`recording_session`,
    /// `src/dispatcher/srs/control.rs:67-91`), for a two-party call: alice sends s-0, bob sends s-1.
    fn two_party() -> serde_json::Value {
        serde_json::json!({
            "session_id": "ZmVkY2JhOTg3NjU0MzIxMA==",
            "sip_session_ids": ["call-1@example.test"],
            "datamode": "complete",
            "participants": [
                {"participant_id": "p-b", "aor": "sip:+15550100002@example.test", "name": "Bob"},
                {"participant_id": "p-a", "aor": "sip:+15550100001@example.test;user=phone", "name": "Alice"},
            ],
            "streams": [
                {"stream_id": "s-0", "label": "1", "media": "audio"},
                {"stream_id": "s-1", "label": "2", "media": "audio"},
            ],
            "participant_stream": [
                {"participant_id": "p-a", "send": ["s-0"], "recv": ["s-1"]},
                {"participant_id": "p-b", "send": ["s-1"], "recv": ["s-0"]},
            ],
        })
    }

    #[test]
    fn the_first_association_s_sender_is_left_whatever_order_the_participants_are_listed_in() {
        let sides = sides(&two_party());
        assert_eq!(
            sides.left.map(|left| left.name),
            Some(Some("Alice".to_owned()))
        );
        assert_eq!(
            sides.right.map(|right| right.name),
            Some(Some("Bob".to_owned()))
        );
    }

    #[test]
    fn a_name_addr_aor_is_read_as_its_uri_with_its_display_name_standing_in() {
        let mut metadata = two_party();
        metadata["participants"][1]["aor"] = serde_json::json!("\"Alice\" <sip:610@192.0.2.20>");
        metadata["participants"][1]["name"] = serde_json::Value::Null;
        let left = sides(&metadata).left.expect("alice is still the left side");
        assert_eq!(left.aor, "sip:610@192.0.2.20");
        assert_eq!(left.name.as_deref(), Some("Alice"));
        // A name the client did give wins over the display name.
        metadata["participants"][1]["name"] = serde_json::json!("Alice Smith");
        assert_eq!(
            sides(&metadata).left.and_then(|left| left.name).as_deref(),
            Some("Alice Smith")
        );
    }

    #[test]
    fn a_participant_naming_nobody_is_not_a_side_and_is_left_out_of_what_is_shown() {
        let mut metadata = two_party();
        // Bob names nobody; Alice is unchanged, the positive control that the others are kept.
        metadata["participants"][0]["aor"] = serde_json::json!("  ");
        metadata["participants"][0]["name"] = serde_json::Value::Null;
        let read = sides(&metadata);
        assert_eq!(
            read.left.map(|left| left.participant_id).as_deref(),
            Some("p-a")
        );
        assert_eq!(read.right, None);
        let shown = tidy(metadata);
        assert_eq!(
            shown["participants"],
            serde_json::json!([
                {"participant_id": "p-a", "aor": "sip:+15550100001@example.test", "name": "Alice"},
            ])
        );
        // Everything else is as the client sent it.
        assert_eq!(
            shown["participant_stream"],
            two_party()["participant_stream"]
        );
    }

    #[test]
    fn careful_metadata_is_shown_as_it_was_sent() {
        let shown = tidy(two_party());
        assert_eq!(
            shown["participants"][0],
            serde_json::json!({"participant_id": "p-b", "aor": "sip:+15550100002@example.test", "name": "Bob"})
        );
        assert_eq!(shown["streams"], two_party()["streams"]);
    }

    #[test]
    fn with_no_associations_the_listed_order_decides() {
        let mut metadata = two_party();
        metadata["participant_stream"] = serde_json::json!([]);
        let sides = sides(&metadata);
        assert_eq!(
            sides.left.map(|left| left.participant_id),
            Some("p-b".to_owned())
        );
        assert_eq!(
            sides.right.map(|right| right.participant_id),
            Some("p-a".to_owned())
        );
    }

    #[test]
    fn a_session_with_one_participant_has_no_right_side() {
        let mut metadata = two_party();
        metadata["participants"] =
            serde_json::json!([{"participant_id": "p-a", "aor": "sip:a@example.test"}]);
        metadata["participant_stream"] =
            serde_json::json!([{"participant_id": "p-a", "send": ["s-0"], "recv": []}]);
        let sides = sides(&metadata);
        assert_eq!(
            sides.left.map(|left| left.aor),
            Some("sip:a@example.test".to_owned())
        );
        assert_eq!(sides.right, None);
        assert_eq!(super::sides(&serde_json::json!({})), Sides::default());
    }

    #[test]
    fn the_delivered_block_names_each_participant_s_side() {
        let delivered = delivered(&two_party());
        assert_eq!(delivered["session_id"], "ZmVkY2JhOTg3NjU0MzIxMA==");
        let participants = delivered["participants"].as_array().unwrap();
        assert_eq!(participants.len(), 2);
        let side = |id: &str| {
            participants
                .iter()
                .find(|participant| participant["participant_id"] == id)
                .map(|participant| participant["side"].clone())
        };
        assert_eq!(side("p-a"), Some(serde_json::json!("left")));
        assert_eq!(side("p-b"), Some(serde_json::json!("right")));
        assert_eq!(delivered["streams"].as_array().map(Vec::len), Some(2));
    }
}
