//! Live SIP registration state: which extensions' phones are registered right now, and whether each
//! registering trunk's outbound registration to its carrier is up.
//!
//! siphon-sip's registrar is the authority, and every node has a siphon-sip of its own. A node reads its
//! siphon-sip's state over the control plane (siphon-pbx-control's `registration_sync`): the whole state
//! whenever it connects, with [`replace_extensions`] and [`replace_trunks`], then each change as it is
//! reported, with [`record_extension`] and [`record_trunk`]. So every row names the node that wrote it,
//! and a node only ever replaces its own rows: two nodes on one database cannot overwrite each other.
//!
//! What is stored is live, not configuration. An extension counts as registered only while one of its
//! bindings has not lapsed (`expires_at > now()`) and the node holding it is a member
//! ([`crate::instances::live_nodes`]): a node that stopped beating stops counting at once, without
//! anything having to delete what it wrote. [`prune`] removes what has lapsed and what a node that is gone
//! for good left behind.

use serde::Serialize;
use siphon_pbx_flow::ids::ExtensionId;

use crate::db::Database;
use crate::error::Result;
use crate::hostnames::Hostname;
use crate::instances::{self, NodeId};
use crate::{TenantId, TrunkId, time};

/// One contact binding a phone holds at siphon-sip's registrar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The Contact URI the phone bound.
    pub contact: String,
    /// Where the REGISTER really came from, as the registrar recorded it
    /// (`sip:<ip>:<port>;transport=<proto>`), if known. This, not the Contact, is what an INVITE from the
    /// same phone comes from.
    pub source: Option<String>,
    /// Seconds until the binding lapses unless the phone refreshes it.
    pub expires_secs: i64,
    /// The digest username the phone registered with, verbatim, if it authenticated. With several
    /// credentials on one extension this is what tells its devices apart: a device credential's username
    /// is `<number>-<suffix>`, the main one's is the number.
    pub auth_username: Option<String>,
}

/// One address-of-record and every binding it holds now, as the registrar keys it (its port included,
/// so a ring dials exactly what the registrar will match). No bindings means it has none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AorBindings {
    pub aor: String,
    pub bindings: Vec<Binding>,
}

/// An extension whose phone is registered, with its live bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionRegistration {
    pub number: ExtensionId,
    pub contacts: Vec<RegisteredContact>,
    /// The most recent time any of its bindings was seen.
    pub last_seen: jiff::Timestamp,
}

/// One live binding of a registered extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredContact {
    pub contact: String,
    pub source: Option<String>,
    pub expires_at: jiff::Timestamp,
    /// The node whose siphon-sip holds the binding.
    pub node: String,
    /// The digest username the phone registered with: which of the extension's credentials it is.
    pub auth_username: Option<String>,
}

/// The state siphon-sip last reported for a trunk's outbound registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrunkState {
    Registered,
    Failed,
    Deregistered,
}

impl TrunkState {
    /// The state a reported change leaves the trunk in. siphon-sip reports `registered`, `refreshed`,
    /// `failed` and `deregistered`, and a refresh keeps it registered. A `snapshot` names no change, only
    /// that the state is being re-reported, so what it is comes from `state`, as [`Self::from_state`]
    /// reads it. `None` when there is nothing settled to store.
    pub fn from_event(event: &str, state: Option<&str>) -> Option<Self> {
        match event {
            "registered" | "refreshed" => Some(Self::Registered),
            "failed" => Some(Self::Failed),
            // An entry that needs an address of its own and has none (siphon-sip 1.15.2) is not
            // registered and will not be until it is given one; see `from_state`.
            "deregistered" | "awaiting_address" => Some(Self::Deregistered),
            "snapshot" => state.and_then(Self::from_state),
            _ => None,
        }
    }

    /// The state an outbound registration's current state stands for. `registering` and `challenging`
    /// are an attempt in flight, and an absent state an entry already removed: the change either ends in
    /// is reported as a change of its own, so neither is read as anything now.
    ///
    /// `awaiting_address` (siphon-sip 1.15.2) is an entry that must register from an address of its own
    /// and has none. It is never due, so unlike an attempt in flight nothing will follow it: it reads as
    /// not registered. No trunk siphon-pbx renders asks for an address of its own, so this is defence
    /// rather than a path in use, and it is not given a stored state of its own for that reason.
    pub fn from_state(state: &str) -> Option<Self> {
        match state {
            "registered" => Some(Self::Registered),
            "failed" => Some(Self::Failed),
            "unregistered" | "awaiting_address" => Some(Self::Deregistered),
            _ => None,
        }
    }

    /// Whether `state` is one siphon-sip is known to report, settled or not. A state outside this list is
    /// one a later siphon-sip added, and reading it as an attempt in flight would hide it: the caller says
    /// so rather than storing nothing in silence.
    pub fn is_known_state(state: &str) -> bool {
        matches!(
            state,
            "unregistered"
                | "registering"
                | "challenging"
                | "registered"
                | "failed"
                | "awaiting_address"
        )
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Failed => "failed",
            Self::Deregistered => "deregistered",
        }
    }
}

/// What siphon-sip reported about one outbound registration, by its AoR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkReport {
    /// The registration's AoR, which names the trunk by its registration number or username and its carrier host.
    pub aor: String,
    /// The settled state it is in, or `None` while an attempt is in flight.
    pub state: Option<TrunkState>,
    /// Seconds left on the binding the carrier granted.
    pub expires_secs: i64,
    pub failure_count: i32,
    /// The last failed attempt's SIP status.
    pub status_code: Option<i32>,
}

/// A trunk's outbound registration state, as one node's siphon-sip reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrunkRegistration {
    pub trunk_id: TrunkId,
    /// The node whose siphon-sip registers the trunk.
    pub node: String,
    pub state: TrunkState,
    /// When the registration lapses unless refreshed, while it is registered.
    pub expires_at: Option<jiff::Timestamp>,
    pub failure_count: i32,
    /// The last failure's SIP status, when the state is failed.
    pub status_code: Option<i32>,
    pub updated_at: jiff::Timestamp,
}

/// Split an address-of-record like `sip:201@pbx.example.com` into its user part and the SIP domain
/// (the realm), normalising the domain the way [`Hostname`] keeps it. The scheme is optional; a port
/// or parameters on the host are dropped. `None` when there is no user or the host is not a hostname.
pub fn parse_aor(aor: &str) -> Option<(String, Hostname)> {
    let without_scheme = aor
        .strip_prefix("sips:")
        .or_else(|| aor.strip_prefix("sip:"))
        .unwrap_or(aor);
    let (user, rest) = without_scheme.rsplit_once('@')?;
    if user.is_empty() {
        return None;
    }
    // Drop a port, transport parameter or anything else after the host.
    let host = rest
        .split([':', ';'])
        .next()
        .filter(|host| !host.is_empty())?;
    let domain = Hostname::parse(host).ok()?;
    Some((user.to_owned(), domain))
}

/// The condition that leaves out the bindings of an extension whose registration was switched off, for a
/// query over `extension_registrations` under `alias`. A switched-off extension is rung, called from and
/// listed as registered by nobody, whatever its siphon-sip still holds: a binding that outlives the switch
/// (a node that was down when it was dropped, a refresh in flight) counts for nothing.
fn registration_allowed(alias: &str) -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM extensions
                     WHERE extensions.tenant_id = {alias}.tenant_id AND extensions.number = {alias}.number
                       AND NOT extensions.registration_allowed)"
    )
}

/// Store `bindings`' AoR as `node`'s registrar now holds it, replacing what that node held for it before,
/// in one transaction. No bindings (a deregister or an expiry) leaves it with none, so its extension reads
/// as offline unless another node holds a binding of it. An AoR for a SIP domain no organisation claims
/// stores nothing, and nothing else is refused: the registrar holds what it holds.
///
/// Each binding's expiry is set on the database clock, the same clock reads compare against.
pub async fn record_extension(
    database: &Database,
    node: &NodeId,
    bindings: &AorBindings,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "DELETE FROM extension_registrations WHERE node_id = $1 AND aor = $2",
            &[&node.as_str(), &bindings.aor],
        )
        .await?;
    insert_bindings(&transaction, node, bindings).await?;
    transaction.commit().await?;
    Ok(())
}

/// Replace everything `node` holds with `registrations`, the whole of what its registrar holds now, in
/// one transaction: an AoR the registrar no longer lists has no binding any more. Every other node's
/// rows are left alone.
pub async fn replace_extensions(
    database: &Database,
    node: &NodeId,
    registrations: &[AorBindings],
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "DELETE FROM extension_registrations WHERE node_id = $1",
            &[&node.as_str()],
        )
        .await?;
    for bindings in registrations {
        insert_bindings(&transaction, node, bindings).await?;
    }
    transaction.commit().await?;
    Ok(())
}

/// Insert one AoR's bindings for `node`, under the organisation whose SIP domain the AoR names. One that
/// names no organisation inserts nothing.
async fn insert_bindings(
    transaction: &tokio_postgres::Transaction<'_>,
    node: &NodeId,
    bindings: &AorBindings,
) -> Result<()> {
    let Some((number, domain)) = parse_aor(&bindings.aor) else {
        tracing::debug!(aor = %bindings.aor, "a registered address-of-record is not one an extension can have");
        return Ok(());
    };
    for binding in &bindings.bindings {
        transaction
            .execute(
                "INSERT INTO extension_registrations
                    (tenant_id, number, contact, source, expires_at, aor, node_id, auth_username)
                 SELECT tenants.id, $2, $3, $4, now() + ($5::bigint * interval '1 second'), $6, $7, $8
                 FROM tenants WHERE tenants.sip_domain = $1
                 ON CONFLICT (node_id, aor, contact) DO UPDATE SET
                    source = EXCLUDED.source, expires_at = EXCLUDED.expires_at,
                    auth_username = EXCLUDED.auth_username, updated_at = now()",
                &[
                    &domain.as_str(),
                    &number,
                    &binding.contact,
                    &binding.source,
                    &binding.expires_secs,
                    &bindings.aor,
                    &node.as_str(),
                    &binding.auth_username,
                ],
            )
            .await?;
    }
    Ok(())
}

/// The address-of-record to dial to reach `number`'s phone: the exact AoR the registrar keyed a live
/// binding under, on any live node, so a call reaches a phone that registered over TLS (whose AoR carries
/// the transport port). `None` when the extension has no live binding, so the caller falls back to the
/// built `sip:<number>@<sip domain>` — which a dial then reports as unreachable, the right outcome for an
/// extension whose phone is not registered.
pub async fn dial_aor(
    database: &Database,
    tenant: &TenantId,
    number: &str,
) -> Result<Option<String>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT aor FROM extension_registrations
                 WHERE tenant_id = $1::text::uuid AND number = $2 AND expires_at > now()
                   AND node_id IN ({}) AND {}
                 ORDER BY updated_at DESC
                 LIMIT 1",
                instances::live_nodes(),
                registration_allowed("extension_registrations")
            ),
            &[&tenant.as_str(), &number],
        )
        .await?;
    Ok(row.map(|row| row.get::<_, String>(0)))
}

/// Whether a URI names a WebSocket transport (`;transport=ws` or `;transport=wss`): how siphon-sip writes
/// the Contact of a browser's binding and the source it recorded for it
/// (`sip:<ip>:<port>;transport=ws`), and how an INVITE's own source is written for comparison
/// (`siphon-pbx-control`'s `incoming::source_of`). The one place that says what a browser is, so the
/// caller's side and the dialled side of a call cannot disagree about it.
pub fn is_browser_source(uri: &str) -> bool {
    uri.split(';').skip(1).any(|parameter| {
        let parameter = parameter.split('?').next().unwrap_or(parameter);
        parameter.eq_ignore_ascii_case("transport=ws")
            || parameter.eq_ignore_ascii_case("transport=wss")
    })
}

/// The SQL form of [`is_browser_source`], for a column that holds such a URI. Kept beside it, and tested
/// against the same inputs, so the two cannot drift apart.
const BROWSER_URI_SQL: &str = "~* ';transport=wss?(;|\\?|$)'";

/// One address-of-record `number` is registered under on one live node, with the address that node is
/// reached at by the others (`instances.cluster_address`), when it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeBinding {
    /// The node whose siphon-sip holds the binding, and so the only one that can ring it.
    pub node: String,
    /// The address-of-record as that node's registrar keyed it.
    pub aor: String,
    /// Where the other nodes reach that node, as its live registry row records it.
    pub cluster_address: Option<String>,
    /// Whether **every** live binding under the address-of-record is a browser's (WebSocket). An
    /// address-of-record with a desk phone beside its browser is not: siphon-sip applies one media profile
    /// to all of an address-of-record's contacts, so a ring has to offer such an extension what the phone
    /// takes (see `siphon-pbx-control`'s `RingTarget::Browser`).
    pub browser_only: bool,
}

/// Every address-of-record `number`'s phones are registered under right now, one per node and AoR, on live
/// nodes only, ordered by node and then AoR so a ring reads the same every time.
///
/// **What ringing an extension needs once there is more than one node.** A registrar is a node's own: a
/// phone registered on node B is reachable through node B's siphon-sip alone, over the connection it
/// registered on, so a ring has to know which node holds each binding and not merely that one does. The
/// address comes from the holding node's own registry row; a node that stopped beating holds nothing here.
pub async fn bindings_by_node(
    database: &Database,
    tenant: &TenantId,
    number: &str,
) -> Result<Vec<NodeBinding>> {
    let connection = database.get().await?;
    let live = instances::live_nodes();
    let allowed = registration_allowed("registrations");
    let rows = connection
        .query(
            &format!(
                "SELECT registrations.node_id, registrations.aor,
                        (SELECT member.cluster_address FROM instances AS member
                          WHERE member.node_id = registrations.node_id
                            AND member.cluster_address IS NOT NULL
                            AND member.node_id IN ({live})
                          ORDER BY member.last_seen DESC
                          LIMIT 1),
                        bool_and(registrations.contact {browser}
                                 OR coalesce(registrations.source, '') {browser})
                 FROM extension_registrations AS registrations
                 WHERE registrations.tenant_id = $1::text::uuid AND registrations.number = $2
                   AND registrations.expires_at > now() AND registrations.node_id IN ({live})
                   AND {allowed}
                 GROUP BY registrations.node_id, registrations.aor
                 ORDER BY registrations.node_id, registrations.aor",
                browser = BROWSER_URI_SQL
            ),
            &[&tenant.as_str(), &number],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| NodeBinding {
            node: row.get(0),
            aor: row.get(1),
            cluster_address: row.get(2),
            browser_only: row.get(3),
        })
        .collect())
}

/// Whether **every** live binding `node` holds under `aor` is a browser's, the same question
/// [`bindings_by_node`] answers for each address-of-record it lists, asked for one the caller already
/// has: the address-of-record a hop names. `false` when nothing is registered under it, which leaves the
/// ring to find that out as a ring does.
pub async fn browser_only_here(database: &Database, node: &str, aor: &str) -> Result<bool> {
    let connection = database.get().await?;
    let allowed = registration_allowed("registrations");
    let row = connection
        .query_opt(
            &format!(
                "SELECT bool_and(registrations.contact {browser}
                                 OR coalesce(registrations.source, '') {browser})
                 FROM extension_registrations AS registrations
                 WHERE registrations.node_id = $1 AND registrations.aor = $2
                   AND registrations.expires_at > now() AND {allowed}",
                browser = BROWSER_URI_SQL
            ),
            &[&node, &aor],
        )
        .await?;
    Ok(row
        .and_then(|row| row.get::<_, Option<bool>>(0))
        .unwrap_or(false))
}

/// Which extension holds the connection a request arrived on, from the source the registrar recorded
/// for its binding (`sip:<ip>:<port>;transport=<proto>`), on any live node.
///
/// This is how an outbound call is tied to the phone that placed it, and so who pays for it. Over TCP and
/// TLS the source port identifies the connection, so a match means the request came in on the one that
/// registered; over UDP it does not, and the caller is asked for separately rather than trusted here. A
/// binding that has lapsed matches nothing, and neither does one a node that is no longer a member
/// wrote, so a phone that stopped registering stops being able to call out.
pub async fn extension_by_source(
    database: &Database,
    source: &str,
) -> Result<Option<(TenantId, ExtensionId)>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT tenant_id::text, number FROM extension_registrations
                 WHERE source = $1 AND expires_at > now() AND node_id IN ({}) AND {}
                 ORDER BY updated_at DESC
                 LIMIT 1",
                instances::live_nodes(),
                registration_allowed("extension_registrations")
            ),
            &[&source],
        )
        .await?;
    Ok(row.map(|row| {
        (
            TenantId::new(row.get::<_, String>(0)),
            ExtensionId::from(row.get::<_, String>(1)),
        )
    }))
}

/// Which extension an INVITE that answered a digest challenge is: `user` (the credential's identity, the
/// extension number) of the organisation whose SIP domain is `realm`, while that extension may register.
///
/// What a phone calling on another connection than the one it registered on is named by (siphon-sip
/// challenges it, since [`extension_by_source`] cannot tie it to a binding). The realm decides the
/// organisation and nothing else does: siphon-sip verified the credential under that realm, against the
/// `sip_credentials` view, which only holds a credential under its own organisation's SIP domain, so a
/// credential of one organisation never names an extension of another.
pub async fn extension_by_digest(
    database: &Database,
    user: &str,
    realm: &str,
) -> Result<Option<(TenantId, ExtensionId)>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenants.id::text, extensions.number
             FROM tenants JOIN extensions ON extensions.tenant_id = tenants.id
             WHERE lower(tenants.sip_domain) = lower($2) AND extensions.number = $1
               AND extensions.registration_allowed",
            &[&user, &realm],
        )
        .await?;
    Ok(row.map(|row| {
        (
            TenantId::new(row.get::<_, String>(0)),
            ExtensionId::from(row.get::<_, String>(1)),
        )
    }))
}

/// Every extension of an organisation whose phone is registered right now on any live node, its live
/// bindings gathered under it, by number.
pub async fn list_extensions(
    database: &Database,
    tenant: &TenantId,
) -> Result<Vec<ExtensionRegistration>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT number, contact, source, expires_at, updated_at, node_id, auth_username
                 FROM extension_registrations
                 WHERE tenant_id = $1::text::uuid AND expires_at > now() AND node_id IN ({}) AND {}
                 ORDER BY length(number), number, contact, node_id",
                instances::live_nodes(),
                registration_allowed("extension_registrations")
            ),
            &[&tenant.as_str()],
        )
        .await?;
    let mut registrations: Vec<ExtensionRegistration> = Vec::new();
    for row in &rows {
        let number = ExtensionId::from(row.get::<_, String>(0));
        let contact = RegisteredContact {
            contact: row.get(1),
            source: row.get(2),
            expires_at: time::timestamp(row.get::<_, std::time::SystemTime>(3))?,
            node: row.get(5),
            auth_username: row.get(6),
        };
        let last_seen = time::timestamp(row.get::<_, std::time::SystemTime>(4))?;
        match registrations.last_mut() {
            Some(existing) if existing.number == number => {
                existing.contacts.push(contact);
                existing.last_seen = existing.last_seen.max(last_seen);
            }
            _ => registrations.push(ExtensionRegistration {
                number,
                contacts: vec![contact],
                last_seen,
            }),
        }
    }
    Ok(registrations)
}

/// The organisation and trunk a carrier registration belongs to, matched by the user and host of its
/// address-of-record against the registering trunks: a trunk's user is its registration number if it has
/// one, else its username ([`crate::trunks::registration_aor`]). `None` when no registering trunk matches.
pub async fn trunk_for(
    database: &Database,
    username: &str,
    host: &Hostname,
) -> Result<Option<(TenantId, TrunkId)>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT tenant_id::text, id::text FROM trunks
             WHERE registers = true AND coalesce(registration_user, username) = $1 AND host = $2",
            &[&username, &host.as_str()],
        )
        .await?;
    if rows.len() > 1 {
        tracing::warn!(
            username,
            host = %host.as_str(),
            "more than one registering trunk matches a registration; taking the first"
        );
    }
    Ok(rows.first().map(|row| {
        (
            TenantId::new(row.get::<_, String>(0)),
            TrunkId::new(row.get::<_, String>(1)),
        )
    }))
}

/// The trunk a report's AoR names, if a registering trunk matches it.
async fn trunk_of(
    database: &Database,
    report: &TrunkReport,
) -> Result<Option<(TenantId, TrunkId)>> {
    let Some((username, host)) = parse_aor(&report.aor) else {
        tracing::debug!(aor = %report.aor, "an outbound registration's AoR names no trunk");
        return Ok(None);
    };
    let matched = trunk_for(database, &username, &host).await?;
    if matched.is_none() {
        tracing::debug!(aor = %report.aor, "an outbound registration matched no registering trunk");
    }
    Ok(matched)
}

/// Store the state `node`'s siphon-sip reported for a trunk's outbound registration, replacing what that
/// node reported for it before. A report with no settled state, or one that matches no registering trunk,
/// stores nothing.
pub async fn record_trunk(database: &Database, node: &NodeId, report: &TrunkReport) -> Result<()> {
    let Some(state) = report.state else {
        return Ok(());
    };
    let Some((tenant, trunk)) = trunk_of(database, report).await? else {
        return Ok(());
    };
    let connection = database.get().await?;
    upsert_trunk(&*connection, node, &tenant, &trunk, state, report).await
}

/// Replace every trunk state `node` holds with `reports`, the whole of what its siphon-sip registers now.
/// A trunk whose report has no settled state (an attempt in flight) keeps what this node last stored for
/// it, because the change it ends in is reported on its own; every other trunk this node no longer
/// reports goes. Every other node's rows are left alone.
pub async fn replace_trunks(
    database: &Database,
    node: &NodeId,
    reports: &[TrunkReport],
) -> Result<()> {
    let mut settled = Vec::new();
    let mut kept: Vec<String> = Vec::new();
    for report in reports {
        let Some((tenant, trunk)) = trunk_of(database, report).await? else {
            continue;
        };
        match report.state {
            Some(state) => settled.push((tenant, trunk, state, report)),
            None => kept.push(trunk.as_str().to_owned()),
        }
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let reported: Vec<String> = settled
        .iter()
        .map(|(_, trunk, _, _)| trunk.as_str().to_owned())
        .chain(kept.iter().cloned())
        .collect();
    transaction
        .execute(
            "DELETE FROM trunk_registrations
             WHERE node_id = $1 AND NOT (trunk_id = ANY($2::text[]::uuid[]))",
            &[&node.as_str(), &reported],
        )
        .await?;
    for (tenant, trunk, state, report) in &settled {
        upsert_trunk(&transaction, node, tenant, trunk, *state, report).await?;
    }
    transaction.commit().await?;
    Ok(())
}

async fn upsert_trunk(
    client: &impl tokio_postgres::GenericClient,
    node: &NodeId,
    tenant: &TenantId,
    trunk: &TrunkId,
    state: TrunkState,
    report: &TrunkReport,
) -> Result<()> {
    // The lapse is only meaningful while registered; the failure's status only once it failed.
    let expires_secs = (state == TrunkState::Registered).then_some(report.expires_secs);
    client
        .execute(
            "INSERT INTO trunk_registrations
                (tenant_id, trunk_id, node_id, state, expires_at, failure_count, status_code, updated_at)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4,
                CASE WHEN $5::bigint IS NULL THEN NULL ELSE now() + ($5 * interval '1 second') END,
                $6, $7, now())
             ON CONFLICT (tenant_id, trunk_id, node_id) DO UPDATE SET
                state = EXCLUDED.state, expires_at = EXCLUDED.expires_at,
                failure_count = EXCLUDED.failure_count, status_code = EXCLUDED.status_code,
                updated_at = now()",
            &[
                &tenant.as_str(),
                &trunk.as_str(),
                &node.as_str(),
                &state.as_str(),
                &expires_secs,
                &report.failure_count,
                &report.status_code,
            ],
        )
        .await?;
    Ok(())
}

/// Every trunk registration state an organisation has on a live node: one per trunk and node.
pub async fn list_trunks(database: &Database, tenant: &TenantId) -> Result<Vec<TrunkRegistration>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT trunk_id::text, state, expires_at, failure_count, status_code, updated_at,
                        node_id
                 FROM trunk_registrations
                 WHERE tenant_id = $1::text::uuid AND node_id IN ({})
                 ORDER BY trunk_id, node_id",
                instances::live_nodes()
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let state = match row.get::<_, String>(1).as_str() {
                "registered" => TrunkState::Registered,
                "failed" => TrunkState::Failed,
                "deregistered" => TrunkState::Deregistered,
                other => {
                    return Err(crate::error::Error::Corrupt {
                        what: "trunk registration state",
                        reason: other.to_owned(),
                    });
                }
            };
            Ok(TrunkRegistration {
                trunk_id: TrunkId::new(row.get::<_, String>(0)),
                node: row.get(6),
                state,
                expires_at: row
                    .get::<_, Option<std::time::SystemTime>>(2)
                    .map(time::timestamp)
                    .transpose()?,
                failure_count: row.get(3),
                status_code: row.get(4),
                updated_at: time::timestamp(row.get::<_, std::time::SystemTime>(5))?,
            })
        })
        .collect()
}

/// One trunk's outbound registration at one live node, with what the operator's view names it by: the
/// trunk, the organisation it belongs to and the node that owns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorTrunkRegistration {
    pub trunk_id: TrunkId,
    pub trunk_name: String,
    pub tenant_id: TenantId,
    pub organisation: String,
    /// The node that owns the trunk now (`trunks.owner_node`), which is the one that registers it. `None`
    /// while nobody owns it, for instance between an owner leaving and another taking over.
    pub owner_node: Option<String>,
    /// The node that wrote this row, whose siphon-sip reported the state.
    pub node: String,
    pub state: TrunkState,
    pub expires_at: Option<jiff::Timestamp>,
    pub failure_count: i32,
    pub status_code: Option<i32>,
    /// When the owning siphon-sip last reported, which is the last refresh the registration saw.
    pub updated_at: jiff::Timestamp,
}

/// Every organisation's trunk registrations at every live node, for the operator's System view.
///
/// The cross-tenant counterpart of [`list_trunks`], and read the same way: only rows a live node
/// ([`instances::live_nodes`]) wrote count, so a node that stopped beating takes its reports with it without
/// anything having to delete them. Nothing is asked of any node: each node's `registration_sync` already
/// wrote its siphon-sip's state here.
pub async fn list_trunks_for_operator(
    database: &Database,
) -> Result<Vec<OperatorTrunkRegistration>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT trunk_registrations.trunk_id::text, trunks.name,
                        trunk_registrations.tenant_id::text, tenants.name, trunks.owner_node,
                        trunk_registrations.node_id, trunk_registrations.state,
                        trunk_registrations.expires_at, trunk_registrations.failure_count,
                        trunk_registrations.status_code, trunk_registrations.updated_at
                 FROM trunk_registrations
                 JOIN trunks ON trunks.id = trunk_registrations.trunk_id
                 JOIN tenants ON tenants.id = trunk_registrations.tenant_id
                 WHERE trunk_registrations.node_id IN ({})
                 ORDER BY tenants.name, trunks.name, trunk_registrations.node_id",
                instances::live_nodes()
            ),
            &[],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let state = match row.get::<_, String>(6).as_str() {
                "registered" => TrunkState::Registered,
                "failed" => TrunkState::Failed,
                "deregistered" => TrunkState::Deregistered,
                other => {
                    return Err(crate::error::Error::Corrupt {
                        what: "trunk registration state",
                        reason: other.to_owned(),
                    });
                }
            };
            Ok(OperatorTrunkRegistration {
                trunk_id: TrunkId::new(row.get::<_, String>(0)),
                trunk_name: row.get(1),
                tenant_id: TenantId::new(row.get::<_, String>(2)),
                organisation: row.get(3),
                owner_node: row.get(4),
                node: row.get(5),
                state,
                expires_at: row
                    .get::<_, Option<std::time::SystemTime>>(7)
                    .map(time::timestamp)
                    .transpose()?,
                failure_count: row.get(8),
                status_code: row.get(9),
                updated_at: time::timestamp(row.get::<_, std::time::SystemTime>(10))?,
            })
        })
        .collect()
}

/// Delete the extension bindings that have lapsed, and every row of a node the registry no longer holds
/// at all (`instances` keeps a silent node's row for a day). A node that is merely not live is left
/// alone: its rows already count for nothing, and it replaces them itself when it connects again. Called
/// periodically so the tables drain. Answers how many rows went.
pub async fn prune(database: &Database) -> Result<u64> {
    let connection = database.get().await?;
    let bindings = connection
        .execute(
            "DELETE FROM extension_registrations
             WHERE expires_at <= now()
                OR node_id NOT IN (SELECT node_id FROM instances)",
            &[],
        )
        .await?;
    let trunks = connection
        .execute(
            "DELETE FROM trunk_registrations WHERE node_id NOT IN (SELECT node_id FROM instances)",
            &[],
        )
        .await?;
    Ok(bindings + trunks)
}

/// Where a trunk's outbound registration stands, as the operator's read puts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationStatus {
    /// At least one live node holds the registration.
    Registered,
    /// The trunk registers and no live node holds it, and none was refused: nothing reported yet, or the
    /// node's siphon-sip reports it unregistered, which is a registration it is about to make.
    Registering,
    /// The trunk registers, no live node holds it and at least one was refused or did not get an answer.
    Refused,
    /// The trunk does not register, so there is no registration to read.
    NotRegistering,
}

/// A trunk's outbound registration aggregated over the nodes that report it.
///
/// The rule, in order: a trunk that does not register is `not_registering`, whatever stale rows remain.
/// Otherwise `registered` when any live node holds the registration (`at` is the latest such report);
/// else `refused` when any live node reports a failure (`code` and `at` are those of the most recently
/// reported failure, `code` null when the attempt got no SIP answer); else `registering` (`at` is the latest
/// report of any kind, null when no node has reported). A node that stopped beating is not read
/// ([`list_trunks`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RegistrationSummary {
    pub state: RegistrationStatus,
    /// The SIP status the carrier refused with, only for `refused`.
    pub code: Option<u16>,
    /// When the report the state rests on was made.
    pub at: Option<jiff::Timestamp>,
}

/// Aggregate the reports of one trunk over the nodes ([`RegistrationSummary`] has the rule).
pub fn summarise(registers: bool, reports: &[&TrunkRegistration]) -> RegistrationSummary {
    let latest = |state: Option<TrunkState>| {
        reports
            .iter()
            .filter(|report| state.is_none_or(|wanted| report.state == wanted))
            .max_by_key(|report| report.updated_at)
    };
    if !registers {
        return RegistrationSummary {
            state: RegistrationStatus::NotRegistering,
            code: None,
            at: None,
        };
    }
    if let Some(held) = latest(Some(TrunkState::Registered)) {
        return RegistrationSummary {
            state: RegistrationStatus::Registered,
            code: None,
            at: Some(held.updated_at),
        };
    }
    if let Some(refused) = latest(Some(TrunkState::Failed)) {
        return RegistrationSummary {
            state: RegistrationStatus::Refused,
            code: refused
                .status_code
                .and_then(|code| u16::try_from(code).ok()),
            at: Some(refused.updated_at),
        };
    }
    RegistrationSummary {
        state: RegistrationStatus::Registering,
        code: None,
        at: latest(None).map(|report| report.updated_at),
    }
}

#[cfg(test)]
mod tests {
    use super::is_browser_source;
    use super::{RegistrationStatus, RegistrationSummary, TrunkRegistration, summarise};

    #[test]
    fn a_websocket_uri_is_a_browsers_and_every_other_transport_is_not() {
        for browser in [
            "sip:192.0.2.30:51000;transport=ws",
            "sip:192.0.2.30:51000;transport=wss",
            "sip:k3j2h1g0@z9y8x7.invalid;transport=ws",
            "sip:k3j2h1g0@z9y8x7.invalid;transport=WS;ob",
            "sip:k3j2h1g0@z9y8x7.invalid;ob;transport=wss?x=y",
        ] {
            assert!(is_browser_source(browser), "{browser}");
        }
        // The positive controls above are what make these mean something: the same shapes, one transport
        // away. `wsx` and a parameter value that merely contains `ws` are not WebSocket.
        for phone in [
            "sip:192.0.2.20:40001;transport=tls",
            "sip:192.0.2.20:5060;transport=udp",
            "sip:192.0.2.20:5060;transport=tcp",
            "sip:192.0.2.20:5060",
            "sip:192.0.2.20:5060;transport=wsx",
            "sip:192.0.2.20:5060;user=ws;transport=tls",
            "sip:ws@192.0.2.20:5060;transport=udp",
        ] {
            assert!(!is_browser_source(phone), "{phone}");
        }
    }

    use super::*;

    #[test]
    fn an_aor_splits_into_its_user_and_normalised_sip_domain() {
        let (user, domain) = parse_aor("sip:201@pbx.example.com").expect("aor");
        assert_eq!(user, "201");
        assert_eq!(domain.as_str(), "pbx.example.com");
    }

    #[test]
    fn a_port_transport_or_scheme_on_the_aor_is_handled() {
        assert_eq!(
            parse_aor("sips:trunk@Carrier.EXAMPLE.com:5061;transport=tls"),
            Some((
                "trunk".to_owned(),
                Hostname::parse("carrier.example.com").expect("host")
            )),
        );
        assert_eq!(
            parse_aor("bob@example.com").expect("aor").0,
            "bob".to_owned()
        );
    }

    #[test]
    fn a_missing_user_or_host_is_rejected() {
        for bad in [
            "sip:@example.com",
            "201",
            "sip:201@",
            "sip:201@ ",
            "@example.com",
        ] {
            assert!(parse_aor(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_trunk_event_type_maps_to_a_state_and_a_refresh_keeps_it_registered() {
        assert_eq!(
            TrunkState::from_event("registered", None),
            Some(TrunkState::Registered)
        );
        assert_eq!(
            TrunkState::from_event("refreshed", Some("registered")),
            Some(TrunkState::Registered)
        );
        assert_eq!(
            TrunkState::from_event("failed", Some("failed")),
            Some(TrunkState::Failed)
        );
        // The event is the change: a deregister whose state already reads removed is a deregister.
        assert_eq!(
            TrunkState::from_event("deregistered", None),
            Some(TrunkState::Deregistered)
        );
        assert_eq!(TrunkState::from_event("expired", Some("registered")), None);
    }

    #[test]
    fn a_trunk_snapshot_is_what_its_state_says_and_nothing_while_an_attempt_is_in_flight() {
        assert_eq!(
            TrunkState::from_event("snapshot", Some("registered")),
            Some(TrunkState::Registered)
        );
        assert_eq!(
            TrunkState::from_event("snapshot", Some("failed")),
            Some(TrunkState::Failed)
        );
        assert_eq!(
            TrunkState::from_event("snapshot", Some("unregistered")),
            Some(TrunkState::Deregistered)
        );
        for in_flight in [Some("registering"), Some("challenging"), None] {
            assert_eq!(
                TrunkState::from_event("snapshot", in_flight),
                None,
                "{in_flight:?}"
            );
        }
    }

    #[test]
    fn a_trunk_waiting_for_an_address_reads_as_not_registered_whether_reported_as_a_change_or_a_state()
     {
        // siphon-sip 1.15.2: an entry that must register from an address of its own and has none waits,
        // never due. That is settled, not an attempt in flight, so it cannot keep what was stored before
        // (a trunk that lost its address would otherwise go on reading registered).
        assert_eq!(
            TrunkState::from_event("awaiting_address", Some("awaiting_address")),
            Some(TrunkState::Deregistered)
        );
        assert_eq!(
            TrunkState::from_event("snapshot", Some("awaiting_address")),
            Some(TrunkState::Deregistered)
        );
        assert_eq!(
            TrunkState::from_state("awaiting_address"),
            Some(TrunkState::Deregistered)
        );
        // The positive control: an attempt in flight still reads as nothing to store.
        assert_eq!(TrunkState::from_state("registering"), None);
    }

    #[test]
    fn a_trunk_state_this_release_does_not_know_is_recognised_as_unknown() {
        for unknown in ["parked", "expired", ""] {
            assert!(!TrunkState::is_known_state(unknown), "{unknown:?}");
        }
        for known in [
            "unregistered",
            "registering",
            "challenging",
            "registered",
            "failed",
            "awaiting_address",
        ] {
            assert!(TrunkState::is_known_state(known), "{known:?}");
        }
    }

    fn report(node: &str, state: TrunkState, code: Option<i32>, at: &str) -> TrunkRegistration {
        TrunkRegistration {
            trunk_id: TrunkId::new("5d0e8b2a-7f41-4c93-b6a0-3e9f1c2d4a5b"),
            node: node.to_owned(),
            state,
            expires_at: None,
            failure_count: 0,
            status_code: code,
            updated_at: at.parse().expect("timestamp"),
        }
    }

    fn summary_of(registers: bool, reports: &[TrunkRegistration]) -> RegistrationSummary {
        summarise(registers, &reports.iter().collect::<Vec<_>>())
    }

    #[test]
    fn a_trunk_that_does_not_register_reads_not_registering_whatever_rows_remain() {
        let stale = [report(
            "a",
            TrunkState::Failed,
            Some(403),
            "2026-12-01T10:00:00Z",
        )];
        let summary = summary_of(false, &stale);
        assert_eq!(summary.state, RegistrationStatus::NotRegistering);
        assert_eq!((summary.code, summary.at), (None, None));
        // The control: the same rows on a trunk that does register are read.
        assert_eq!(summary_of(true, &stale).state, RegistrationStatus::Refused);
    }

    #[test]
    fn a_registering_trunk_nobody_has_reported_is_registering_with_no_time() {
        let summary = summary_of(true, &[]);
        assert_eq!(summary.state, RegistrationStatus::Registering);
        assert_eq!((summary.code, summary.at), (None, None));
    }

    #[test]
    fn an_unregistered_report_is_registering_at_its_time() {
        let summary = summary_of(
            true,
            &[report(
                "a",
                TrunkState::Deregistered,
                None,
                "2026-12-01T10:00:00Z",
            )],
        );
        assert_eq!(summary.state, RegistrationStatus::Registering);
        assert_eq!(
            summary.at,
            Some("2026-12-01T10:00:00Z".parse().expect("time"))
        );
    }

    #[test]
    fn a_registered_report_is_registered_with_no_code() {
        let summary = summary_of(
            true,
            &[report(
                "a",
                TrunkState::Registered,
                None,
                "2026-12-01T10:00:00Z",
            )],
        );
        assert_eq!(summary.state, RegistrationStatus::Registered);
        assert_eq!(summary.code, None);
    }

    #[test]
    fn one_node_holding_the_registration_outweighs_another_that_was_refused() {
        let reports = [
            report("a", TrunkState::Failed, Some(403), "2026-12-01T10:05:00Z"),
            report("b", TrunkState::Registered, None, "2026-12-01T10:00:00Z"),
        ];
        let summary = summary_of(true, &reports);
        assert_eq!(summary.state, RegistrationStatus::Registered);
        assert_eq!(summary.code, None);
        assert_eq!(
            summary.at,
            Some("2026-12-01T10:00:00Z".parse().expect("time"))
        );
        // The control: without the node that holds it, the refusal is what is read.
        assert_eq!(
            summary_of(true, &reports[..1]).state,
            RegistrationStatus::Refused
        );
    }

    #[test]
    fn refusals_on_two_nodes_read_the_latest_code_and_a_refusal_outweighs_an_unregistered_node() {
        let reports = [
            report("a", TrunkState::Failed, Some(401), "2026-12-01T10:00:00Z"),
            report("b", TrunkState::Failed, Some(403), "2026-12-01T10:07:00Z"),
            report("c", TrunkState::Deregistered, None, "2026-12-01T10:09:00Z"),
        ];
        let summary = summary_of(true, &reports);
        assert_eq!(summary.state, RegistrationStatus::Refused);
        assert_eq!(summary.code, Some(403));
        assert_eq!(
            summary.at,
            Some("2026-12-01T10:07:00Z".parse().expect("time"))
        );
    }

    #[test]
    fn a_refusal_without_a_status_code_reads_a_null_code() {
        let summary = summary_of(
            true,
            &[report(
                "a",
                TrunkState::Failed,
                None,
                "2026-12-01T10:00:00Z",
            )],
        );
        assert_eq!(summary.state, RegistrationStatus::Refused);
        assert_eq!(summary.code, None);
    }
}
