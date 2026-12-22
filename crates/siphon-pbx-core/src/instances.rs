//! The registry of running siphon-pbx processes, and which nodes are members right now.
//!
//! Each process registers when it starts, refreshes its row while it runs and removes it when it
//! stops. During a rolling upgrade this is how the new release knows an older one is still running
//! (and which schema it needs), and how the UI can show both. When more than one siphon-pbx node runs
//! on one database, [`live`] is the membership every node reads, and each row names its node by
//! [`NodeId`]; which one leads is [`crate::leader`]'s.

use std::net::IpAddr;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::Result;
use crate::migrate::INSTANCE_LIVENESS;

/// How often a running process refreshes its registration and renews or claims the leader lease. Well
/// inside [`INSTANCE_LIVENESS`], so a missed beat or two does not make it look gone.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(10);

/// The longest a node id may be: a DNS label's length, so a hostname-shaped id always fits.
pub const NODE_ID_MAX: usize = 63;

/// Which siphon-pbx node a process is, and what that node's siphon-sip calls itself to the media engine
/// (`server.instance_id`).
///
/// **The default is the constant [`NodeId::DEFAULT`], not the hostname, deliberately.** siphon-rtp
/// scopes a controller to this identity: the calls a connection owns, and the calls a reconnecting
/// siphon-sip may enumerate and reclaim, are the ones claimed under it. In a container the hostname is
/// the container id, which changes every time the stack is recreated, so a hostname default would make a
/// restarted siphon-sip a stranger to its own calls — and the upgrade that introduced it would strand
/// every call up during that restart, since the value would move from the constant every earlier release
/// rendered to something new. The constant keeps the rendered file byte-for-byte what it was, so a
/// single-node deployment changes nothing. Running more than one node on one database means setting a
/// distinct, stable id on each (`SIPHON_PBX_NODE_ID`); two nodes on the default would claim one identity.
///
/// ASCII letters, digits, `.`, `_` and `-`, starting with a letter or a digit, at most [`NODE_ID_MAX`]
/// characters. That keeps it safe in siphon-sip's YAML (no `${`, no quoting) and in a log line.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct NodeId(String);

/// Why a node id was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NodeIdError {
    #[error("a node id cannot be empty")]
    Empty,
    #[error("a node id may have at most {NODE_ID_MAX} characters")]
    TooLong,
    #[error(
        "a node id may hold only ASCII letters, digits, '.', '_' and '-', and must start with a letter or a digit"
    )]
    Characters,
}

impl NodeId {
    /// The id a node has when none is configured: what siphon-sip's `server.instance_id` was before node
    /// ids existed. See the type's own documentation for why it is not the hostname.
    pub const DEFAULT: &'static str = "siphon-pbx";

    /// `text`, trimmed, if it is a usable node id.
    pub fn parse(text: &str) -> std::result::Result<Self, NodeIdError> {
        let text = text.trim();
        let mut characters = text.chars();
        let Some(first) = characters.next() else {
            return Err(NodeIdError::Empty);
        };
        if text.len() > NODE_ID_MAX {
            return Err(NodeIdError::TooLong);
        }
        if !first.is_ascii_alphanumeric()
            || !characters.all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
            })
        {
            return Err(NodeIdError::Characters);
        }
        Ok(Self(text.to_owned()))
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for NodeId {
    fn default() -> Self {
        Self(Self::DEFAULT.to_owned())
    }
}

impl TryFrom<String> for NodeId {
    type Error = NodeIdError;

    fn try_from(value: String) -> std::result::Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<NodeId> for String {
    fn from(value: NodeId) -> Self {
        value.0
    }
}

impl std::fmt::Display for NodeId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A running process as the registry records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Instance {
    pub id: String,
    /// The node it runs as. Two rows share one only while a node restarts or upgrades in place.
    pub node_id: String,
    pub release: String,
    pub schema_version: i32,
    pub started_at: jiff::Timestamp,
    pub last_seen: jiff::Timestamp,
    /// Whether this process holds the leader lease now, by the database's clock.
    pub leader: bool,
    /// Whether this process serves a siphon-sip, and so takes part in deciding which node registers each
    /// trunk ([`crate::trunk_ownership`]).
    pub registers_trunks: bool,
    /// The address the other nodes reach this one at, when one is configured.
    pub cluster_address: Option<String>,
}

/// What a process does among the nodes on its database, beyond being one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Role {
    /// Whether it serves a siphon-sip the trunks to register to. Only such a process takes trunks in
    /// [`crate::trunk_ownership`]: one without a siphon-sip would take its share and register none of it.
    pub registers_trunks: bool,
    /// The address the other nodes reach this one at (`SIPHON_PBX_CLUSTER_ADDRESS`), when configured.
    pub cluster_address: Option<IpAddr>,
    /// The URIs this node's TURN relay is reached at (`SIPHON_PBX_TURN_URIS`); empty where it has none.
    /// Written with every heartbeat, so [`live_turn_uris`] knows every live node's.
    pub turn_uris: Vec<String>,
    /// Whether it takes part in queue ownership ([`crate::queue_leases`]): runs the engine of a queue it owns
    /// and drives the owner's for a queue it does not. Written once, at registration. Every live member must
    /// have it before any node relies on a queue having one owner.
    pub queue_owner: bool,
}

/// This process's registration: its own row, the node it registered as, and its role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub id: String,
    pub node: NodeId,
    pub role: Role,
}

/// Register this process as `node`, in `role`.
pub async fn register(
    database: &Database,
    node: &NodeId,
    role: &Role,
    release: &str,
    schema_version: i32,
) -> Result<Registration> {
    let connection = database.get().await?;
    let cluster_address = role.cluster_address.map(|address| address.to_string());
    let turn_uris = stored_turn_uris(&role.turn_uris);
    let row = connection
        .query_one(
            "INSERT INTO instances
                 (node_id, release, schema_version, registers_trunks, cluster_address, turn_uris,
                  queue_owner)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             RETURNING id::text",
            &[
                &node.as_str(),
                &release,
                &schema_version,
                &role.registers_trunks,
                &cluster_address,
                &turn_uris,
                &role.queue_owner,
            ],
        )
        .await?;
    Ok(Registration {
        id: row.get(0),
        node: node.clone(),
        role: role.clone(),
    })
}

/// Refresh this process's registration. A row that is gone (removed by hand, or pruned after a
/// long stall) is put back, so the registry never loses a process that is still running.
pub async fn heartbeat(
    database: &Database,
    registration: &Registration,
    release: &str,
    schema_version: i32,
) -> Result<()> {
    let connection = database.get().await?;
    let cluster_address = registration
        .role
        .cluster_address
        .map(|address| address.to_string());
    let turn_uris = stored_turn_uris(&registration.role.turn_uris);
    connection
        .execute(
            "INSERT INTO instances
                 (id, node_id, release, schema_version, registers_trunks, cluster_address, turn_uris,
                  queue_owner)
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (id) DO UPDATE SET last_seen = now(), turn_uris = EXCLUDED.turn_uris",
            &[
                &registration.id,
                &registration.node.as_str(),
                &release,
                &schema_version,
                &registration.role.registers_trunks,
                &cluster_address,
                &turn_uris,
                &registration.role.queue_owner,
            ],
        )
        .await?;
    connection
        .execute(
            "DELETE FROM instances WHERE last_seen < now() - interval '1 day'",
            &[],
        )
        .await?;
    Ok(())
}

/// What a role's TURN URIs are stored as: `NULL` for a node with no relay, not an empty array.
fn stored_turn_uris(uris: &[String]) -> Option<Vec<String>> {
    (!uris.is_empty()).then(|| uris.to_vec())
}

/// The TURN URIs of every live node that has a relay, one list per node, in a stable order. A node that
/// stopped beating is not among them: the rule is `is_live`, the one [`live`] reads membership by.
pub async fn live_turn_uris(database: &Database) -> Result<Vec<Vec<String>>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT instances.turn_uris FROM instances
                 WHERE {} AND instances.turn_uris IS NOT NULL
                 ORDER BY instances.node_id, instances.started_at",
                is_live("instances")
            ),
            &[],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// How long another process may beat under this one's node id before it is reported: the longest a rolling
/// upgrade is expected to take to drain the old release's calls. The old and the new release share a node id
/// while that happens, which is supported; two real nodes on one id would stay past this.
pub const SHARING_DRAIN_WINDOW: Duration = Duration::from_secs(15 * 60);

/// How many other processes are beating under this registration's node id right now: different instance id,
/// heartbeat inside [`INSTANCE_LIVENESS`]. A rolling upgrade has one for as long as the old release drains; a
/// crashed predecessor's row counts until it ages out, which the drain window outlasts.
pub async fn sharing_node_id(database: &Database, registration: &Registration) -> Result<usize> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            &format!(
                "SELECT count(*) FROM instances
                 WHERE instances.node_id = $1 AND instances.id <> $2::text::uuid AND {}",
                is_live("instances")
            ),
            &[&registration.node.as_str(), &registration.id],
        )
        .await?;
    Ok(usize::try_from(row.get::<_, i64>(0)).unwrap_or(usize::MAX))
}

/// Decides when processes sharing a node id are worth shouting about: only once some have been seen
/// continuously for [`SHARING_DRAIN_WINDOW`]. Time is passed in, so it is deterministic under test.
#[derive(Debug, Default)]
pub struct SharedNodeIdWatch {
    since: Option<jiff::Timestamp>,
}

impl SharedNodeIdWatch {
    /// Note that `sharing` other processes were seen at `now`. Returns how many to report: `sharing` once
    /// they have been there for the whole window, otherwise 0 (a rolling upgrade clearing itself).
    pub fn observe(&mut self, sharing: usize, now: jiff::Timestamp) -> usize {
        if sharing == 0 {
            self.since = None;
            return 0;
        }
        let since = *self.since.get_or_insert(now);
        let window = jiff::SignedDuration::from_secs(
            i64::try_from(SHARING_DRAIN_WINDOW.as_secs()).unwrap_or(i64::MAX),
        );
        if now.duration_since(since) >= window {
            sharing
        } else {
            0
        }
    }
}

/// A subquery naming the id of every live instance (process), for a query that keeps only what a running
/// process owns: `... WHERE instance_id IN (<this>)`. By the same rule as [`live_nodes`].
pub fn live_instances() -> String {
    format!(
        "SELECT member.id FROM instances AS member WHERE {}",
        is_live("member")
    )
}

/// Remove this process's registration, on a clean shutdown. The leader lease, when this process holds
/// it, goes with the row, so another node takes over at its next beat rather than after the lease runs out.
pub async fn deregister(database: &Database, registration: &Registration) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM instances WHERE id = $1::text::uuid",
            &[&registration.id],
        )
        .await?;
    Ok(())
}

/// The SQL condition that the `instances` row aliased `table` is a member: its heartbeat was seen within
/// [`INSTANCE_LIVENESS`] by the database's clock. [`live`] reads membership through it, and so does
/// [`live_nodes`], so a node is a member by one rule whichever asks.
pub(crate) fn is_live(table: &str) -> String {
    format!(
        "{table}.last_seen > now() - interval '{} seconds'",
        INSTANCE_LIVENESS.as_secs()
    )
}

/// A subquery naming the node id of every member, for a query that keeps only what a live node wrote:
/// `... WHERE node_id IN (<this>)`. A node that stopped beating stops counting the moment [`live`] stops
/// listing it, without anything having to delete what it wrote.
pub fn live_nodes() -> String {
    format!(
        "SELECT member.node_id FROM instances AS member WHERE {}",
        is_live("member")
    )
}

/// The SQL condition that a row naming its process in `instance_id` and its node in `node_id` is still stood
/// behind by a live member: the process, when the row names one, otherwise the node. **Never the node of a row
/// that names its process**: the old and the new release of an upgrade in place share a node id, and the old
/// one's calls are live. The one rule every per-call slot (a translated call's, a trunk call's) is counted by.
pub(crate) fn held_by_a_live_process() -> String {
    format!(
        "((instance_id IS NOT NULL AND instance_id IN ({})) OR (instance_id IS NULL AND node_id IN ({})))",
        live_instances(),
        live_nodes()
    )
}

/// A subquery naming the node id of every member that serves a siphon-sip: the nodes that take part in
/// [`crate::trunk_ownership`]. Membership by the same rule as [`live_nodes`].
pub fn live_trunk_nodes() -> String {
    format!(
        "SELECT member.node_id FROM instances AS member WHERE {} AND member.registers_trunks",
        is_live("member")
    )
}

/// Whether `node` is a member now: some process running as it beat within [`INSTANCE_LIVENESS`], by the
/// database's clock and the same rule [`live`] reads membership by. What a node receiving another node's
/// signed hop checks the sender against: a node that stopped beating sends nothing that is acted on.
pub async fn is_live_member(database: &Database, node: &NodeId) -> Result<bool> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM instances AS member WHERE member.node_id = $1 AND {})",
                is_live("member")
            ),
            &[&node.as_str()],
        )
        .await?;
    Ok(row.get(0))
}

/// The members: every process whose heartbeat the database saw within [`INSTANCE_LIVENESS`], oldest
/// schema first, each saying whether it holds the leader lease.
///
/// **The one place membership is read.** The migration guard, the System view and the metrics all ask
/// this, so a node is a member by one rule everywhere. Both the liveness window and the lease's expiry
/// are measured against the database's `now()`, never a node's own clock, so two nodes whose clocks
/// disagree still agree on who is live and who leads.
pub async fn live(database: &Database) -> Result<Vec<Instance>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT instances.id::text, instances.node_id, instances.release,
                        instances.schema_version, instances.started_at, instances.last_seen,
                        cluster_leader.instance_id IS NOT NULL,
                        instances.registers_trunks, instances.cluster_address
                 FROM instances
                 LEFT JOIN cluster_leader
                   ON cluster_leader.instance_id = instances.id AND cluster_leader.expires_at > now()
                 WHERE {}
                 ORDER BY instances.schema_version, instances.started_at",
                is_live("instances")
            ),
            &[],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Instance {
                id: row.get(0),
                node_id: row.get(1),
                release: row.get(2),
                schema_version: row.get(3),
                started_at: crate::time::timestamp(row.get::<_, SystemTime>(4))?,
                last_seen: crate::time::timestamp(row.get::<_, SystemTime>(5))?,
                leader: row.get(6),
                registers_trunks: row.get(7),
                cluster_address: row.get(8),
            })
        })
        .collect()
}

/// The nodes that registered, stopped beating, and have not come back: the latest row of each node that has
/// no member now, most recently seen first.
///
/// What the System view shows as **down**: it is in the registry and stale, which is a node that was killed
/// or lost, as opposed to one that stopped cleanly ([`deregister`] removes its row, so it is simply not
/// there) or one that never existed. A row is kept for a day after its last heartbeat (the prune in
/// [`heartbeat`]), so that is how long a lost node stays named. A node id with a live process is never listed
/// here, whatever stale rows its earlier processes left behind: a node that restarted is a member.
pub async fn down(database: &Database) -> Result<Vec<Instance>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT DISTINCT ON (instances.node_id)
                        instances.id::text, instances.node_id, instances.release,
                        instances.schema_version, instances.started_at, instances.last_seen,
                        instances.registers_trunks, instances.cluster_address
                 FROM instances
                 WHERE NOT ({}) AND instances.node_id NOT IN ({})
                 ORDER BY instances.node_id, instances.last_seen DESC",
                is_live("instances"),
                live_nodes()
            ),
            &[],
        )
        .await?;
    let mut lost = rows
        .iter()
        .map(|row| {
            Ok(Instance {
                id: row.get(0),
                node_id: row.get(1),
                release: row.get(2),
                schema_version: row.get(3),
                started_at: crate::time::timestamp(row.get::<_, SystemTime>(4))?,
                last_seen: crate::time::timestamp(row.get::<_, SystemTime>(5))?,
                // A lease is held by a process that beats, so a stale one holds none.
                leader: false,
                registers_trunks: row.get(6),
                cluster_address: row.get(7),
            })
        })
        .collect::<Result<Vec<Instance>>>()?;
    lost.sort_by_key(|instance| std::cmp::Reverse(instance.last_seen));
    Ok(lost)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_node_id_is_what_siphon_sip_was_always_told() {
        // A single-node deployment that sets nothing must render the identity every earlier release did,
        // or the upgrade restart strands every call siphon-rtp holds under the old one.
        assert_eq!(NodeId::default().as_str(), "siphon-pbx");
        assert_eq!(
            NodeId::parse(NodeId::DEFAULT).expect("the default parses"),
            NodeId::default()
        );
    }

    #[test]
    fn a_node_id_is_trimmed_and_takes_hostname_shaped_names() {
        assert_eq!(
            NodeId::parse("  pbx-node-2 ").expect("valid").as_str(),
            "pbx-node-2"
        );
        assert!(NodeId::parse("node_a.example").is_ok());
        assert!(NodeId::parse("7f3c9a2b1d04").is_ok());
        assert!(NodeId::parse(&"a".repeat(NODE_ID_MAX)).is_ok());
    }

    #[test]
    fn a_node_id_that_could_not_be_written_safely_is_refused() {
        assert_eq!(NodeId::parse("   "), Err(NodeIdError::Empty));
        assert_eq!(
            NodeId::parse(&"a".repeat(NODE_ID_MAX + 1)),
            Err(NodeIdError::TooLong)
        );
        for bad in [
            "-node",
            ".node",
            "node one",
            "node${HOME}",
            "nöde",
            "node:1",
            "a/b",
        ] {
            assert_eq!(
                NodeId::parse(bad),
                Err(NodeIdError::Characters),
                "{bad:?} must be refused"
            );
        }
    }

    fn at(seconds: i64) -> jiff::Timestamp {
        "2026-11-29T09:00:00Z"
            .parse::<jiff::Timestamp>()
            .expect("a timestamp")
            + jiff::SignedDuration::from_secs(seconds)
    }

    #[test]
    fn sharing_is_reported_only_once_it_has_outlasted_the_drain_window() {
        let window = i64::try_from(SHARING_DRAIN_WINDOW.as_secs()).expect("fits");
        let mut watch = SharedNodeIdWatch::default();
        assert_eq!(watch.observe(1, at(0)), 0, "just seen: an upgrade starting");
        assert_eq!(
            watch.observe(1, at(window - 1)),
            0,
            "still inside the window"
        );
        // The positive control: the same sighting, one second later.
        assert_eq!(watch.observe(1, at(window)), 1);
        assert_eq!(watch.observe(2, at(window + 60)), 2);
    }

    #[test]
    fn a_sharing_that_clears_starts_its_window_again() {
        let window = i64::try_from(SHARING_DRAIN_WINDOW.as_secs()).expect("fits");
        let mut watch = SharedNodeIdWatch::default();
        assert_eq!(watch.observe(1, at(0)), 0);
        assert_eq!(watch.observe(0, at(window - 10)), 0, "the upgrade drained");
        assert_eq!(
            watch.observe(1, at(window + 10)),
            0,
            "a new one starts afresh"
        );
        assert_eq!(watch.observe(1, at(2 * window + 10)), 1);
    }

    #[test]
    fn the_drain_window_is_far_longer_than_the_liveness_window() {
        assert!(SHARING_DRAIN_WINDOW > INSTANCE_LIVENESS * 10);
    }

    #[test]
    fn a_node_id_deserialises_through_the_same_check() {
        let parsed: NodeId = serde_json::from_str("\"node-b\"").expect("valid");
        assert_eq!(parsed.as_str(), "node-b");
        assert!(serde_json::from_str::<NodeId>("\"bad id\"").is_err());
        assert_eq!(
            serde_json::to_string(&parsed).expect("serialise"),
            "\"node-b\""
        );
    }
}
