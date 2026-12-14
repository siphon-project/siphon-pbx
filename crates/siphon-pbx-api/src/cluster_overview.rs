//! The System view's Overview, for the whole cluster rather than for the node that answered.
//!
//! What describes a node is read from two places, and each is read where it is already known:
//!
//! * **The database**: who the nodes are ([`siphon_pbx_core::instances`]), which of them is the leader, the
//!   release and schema each runs, when it started and last beat, which have gone quiet, and how many trunks
//!   each owns ([`siphon_pbx_core::trunk_ownership::owned_counts`]). These are the same on whichever node is
//!   asked.
//! * **The node itself**: its siphon-sip and its media engine, and the calls it carries. Only that node's
//!   process can say, so the node that answered asks the others through the operator fan-out
//!   ([`crate::cluster_operator`], signed under the cluster key like every node-to-node hop) and reads its own
//!   directly.
//!
//! # Down, unreachable, and neither
//!
//! * **Down** is a node in the registry whose heartbeat stopped and that has no live process
//!   ([`siphon_pbx_core::instances::down`]): killed or lost. A node that stopped cleanly removes its own row,
//!   so it is not listed at all, and that is deliberate: nobody has to be told a node was shut down by hand.
//! * **Unreachable** is a node that is live by its heartbeat and did not answer the question. Its database
//!   facts are still shown, because they are true; what only it can say is shown as missing, with why.
//!
//! Neither is ever turned into a zero. A total that is short of a node says so ([`Totals::partial`]) rather
//! than passing for the whole.
//!
//! # A half-done upgrade
//!
//! Every live process is compared, not only one per node id: a node being upgraded in place has an old
//! process draining beside the new one for a while, and that is a mixed fleet too ([`Mismatch`]).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::instances::{self, Instance, NodeId};
use siphon_pbx_core::migrate::latest_version;
use siphon_pbx_core::system::engine::EngineState;
use siphon_pbx_core::system::sip_admin::Health;
use siphon_pbx_core::trunk_ownership;

use crate::AppState;
use crate::cluster_operator::{self, Fanout, Unreachable};
use crate::error::ApiResult;
use crate::routes::operator_system::Reading;
use crate::session::CurrentOperator;

/// The route a node answers the others on, under [`cluster_operator::PREFIX`].
pub(crate) const ROUTE: &str = "overview";

/// What siphon-sip says about itself on one node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SipHere {
    /// The release siphon-sip reports in its own metrics snapshot.
    pub version: Reading<String>,
    /// Liveness and uptime. Always answered while the process is alive.
    pub health: Reading<Health>,
    /// Whether siphon-sip is refusing new work.
    pub draining: Reading<bool>,
}

/// The calls one node's adapter carries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallsHere {
    /// Whether this node is set up to take live calls at all.
    pub configured: bool,
    /// Whether its control plane answered the last time it was asked.
    pub connected: bool,
    pub in_progress: u64,
}

/// What only one node can say about itself: what its siphon-sip and its media engine are doing and how many
/// calls it carries. Answered by every node on `/cluster/operator/overview` and read in-process on the node
/// that serves the page.
///
/// **siphon-rtp's release is not here.** The engine exposes none over its HTTP listener (its `/metrics`
/// carries no build label and the one place that names the release is a control command siphon-pbx does not
/// send it), so there is nothing to show and no field that pretends otherwise.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeHere {
    pub sip: SipHere,
    pub media: Reading<EngineState>,
    pub calls: CallsHere,
}

/// Where a node stands.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    /// Its heartbeat is current. `here` says what it reported, or `reason` says why it did not.
    Live,
    /// Live by its heartbeat, and it did not answer.
    Unreachable,
    /// In the registry, and its heartbeat stopped.
    Down,
}

/// One node.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NodeRow {
    pub node_id: String,
    /// Whether this is the node that answered the request.
    pub serving: bool,
    pub status: NodeStatus,
    /// Why a node is unreachable, in the words of the failure.
    pub reason: Option<String>,
    pub release: String,
    pub schema_version: i32,
    /// Absent only for the serving node when it has no registry row to read them from.
    pub started_at: Option<jiff::Timestamp>,
    pub last_seen: Option<jiff::Timestamp>,
    pub leader: bool,
    pub registers_trunks: bool,
    pub cluster_address: Option<String>,
    /// Trunks it holds a running lease on.
    pub trunks_owned: i64,
    /// What it said about itself. Absent for a node that is down or did not answer.
    pub here: Option<NodeHere>,
}

/// Sums over the nodes, each saying what it covers.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Totals {
    pub nodes: usize,
    pub live: usize,
    pub unreachable: usize,
    pub down: usize,
    /// Calls in progress on the nodes that reported.
    pub calls_in_progress: u64,
    /// Trunks under a running lease, all nodes.
    pub trunks_owned: i64,
    /// True when a live node did not report, so [`Self::calls_in_progress`] is a floor.
    pub partial: bool,
}

/// Live processes that are not all one build.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Mismatch {
    /// Every release running, sorted.
    pub releases: Vec<String>,
    /// Every schema version running, sorted.
    pub schema_versions: Vec<i32>,
}

/// The whole cluster, as the node that answered sees it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ClusterOverview {
    /// The node that answered, so the header can say whose view this is.
    pub serving_node: String,
    /// The serving node's own release and schema, which is what it was built with whatever the others run.
    pub release: String,
    pub schema_version: i32,
    /// When it was read, by the serving node's clock: what uptimes and heartbeat ages are measured to.
    pub read_at: jiff::Timestamp,
    /// More than one node is known, live or down. A single node reads as it always did.
    pub clustered: bool,
    /// Live nodes by name, then the ones that are down.
    pub nodes: Vec<NodeRow>,
    pub totals: Totals,
    /// Present only when the live processes are not all one release and schema.
    pub mismatch: Option<Mismatch>,
}

/// This node's own answer: read in-process, which is also what it answers a peer.
pub(crate) async fn here(state: &AppState) -> NodeHere {
    let sip = match &state.sip_admin {
        None => SipHere {
            version: Reading::not_configured(),
            health: Reading::not_configured(),
            draining: Reading::not_configured(),
        },
        Some(admin) => {
            // One after another, as the System view's own sip panel does: loopback, and a siphon-sip that is
            // struggling is not asked three things at once.
            let health = Reading::from(admin.health().await);
            let draining = Reading::from(admin.is_draining().await);
            let metrics = Reading::from(admin.metrics().await);
            SipHere {
                version: version_of(&metrics),
                health,
                draining,
            }
        }
    };
    let media = match &state.media_engine {
        Some(engine) => Reading::from(engine.state().await),
        None => Reading::not_configured(),
    };
    let snapshot = state.live_calls.snapshot();
    NodeHere {
        sip,
        media,
        calls: CallsHere {
            configured: snapshot.configured,
            connected: snapshot.connected,
            in_progress: snapshot.in_progress,
        },
    }
}

/// siphon-sip's release out of its metrics snapshot. A snapshot that was read and names none is a reading
/// that failed, with that said, rather than a blank.
fn version_of(metrics: &Reading<serde_json::Value>) -> Reading<String> {
    match (&metrics.value, &metrics.unavailable) {
        (Some(snapshot), _) => match snapshot.get("version").and_then(serde_json::Value::as_str) {
            Some(version) => Reading::read(version.to_owned()),
            None => Reading::unavailable("siphon-sip's snapshot names no version"),
        },
        (None, Some(reason)) => Reading::unavailable(reason),
        (None, None) => Reading::not_configured(),
    }
}

/// What a node answers another that asks for its overview. Anything that is not another live member's signed
/// request is a `404`, as every route under [`cluster_operator::PREFIX`] answers.
pub(crate) async fn overview_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<NodeHere>, StatusCode> {
    cluster_operator::verify(&state, &headers, "GET", &uri, &[]).await?;
    Ok(Json(here(&state).await))
}

/// What [`assemble`] is given, so it does no I/O and a test can hand it any situation.
pub(crate) struct Inputs {
    pub serving: NodeId,
    pub serving_release: String,
    pub serving_schema: i32,
    pub read_at: jiff::Timestamp,
    /// Every live process, as the registry lists them.
    pub live: Vec<Instance>,
    /// The nodes that are in the registry and stopped beating.
    pub down: Vec<Instance>,
    pub trunks_owned: BTreeMap<String, i64>,
    /// The serving node's own answer.
    pub local: NodeHere,
    /// What asking the other live nodes produced.
    pub asked: Fanout<NodeHere>,
}

/// Put the pieces together. Pure.
pub(crate) fn assemble(inputs: Inputs) -> ClusterOverview {
    let Inputs {
        serving,
        serving_release,
        serving_schema,
        read_at,
        live,
        down,
        trunks_owned,
        local,
        asked,
    } = inputs;
    let mismatch = mismatch_of(&live);

    let owned = |node: &str| trunks_owned.get(node).copied().unwrap_or(0);
    let mut answers: BTreeMap<String, NodeHere> = asked
        .answers
        .into_iter()
        .map(|(node, answer)| (node.to_string(), answer))
        .collect();
    let refusals: BTreeMap<String, String> = asked
        .unreachable
        .into_iter()
        .map(|Unreachable { node, reason }| (node, reason))
        .collect();

    // One row per node id: the newest process, which is the one a restart or an upgrade leaves running.
    let mut newest: BTreeMap<String, &Instance> = BTreeMap::new();
    for instance in &live {
        match newest.get(&instance.node_id) {
            Some(held) if held.started_at >= instance.started_at => {}
            _ => {
                newest.insert(instance.node_id.clone(), instance);
            }
        }
    }

    let mut nodes: Vec<NodeRow> = newest
        .values()
        .map(|instance| {
            let serving_row = instance.node_id == serving.as_str();
            let (status, reason, here) = if serving_row {
                (NodeStatus::Live, None, Some(local.clone()))
            } else if let Some(answer) = answers.remove(&instance.node_id) {
                (NodeStatus::Live, None, Some(answer))
            } else {
                // Named by the fan-out when it tried; otherwise it was never asked, which is what a serving
                // node with no cluster address of its own does to every other node.
                let reason = refusals.get(&instance.node_id).cloned().unwrap_or_else(|| {
                    "this node was not asked: the node serving this page has no cluster address, so it cannot reach another node"
                        .to_owned()
                });
                (NodeStatus::Unreachable, Some(reason), None)
            };
            NodeRow {
                node_id: instance.node_id.clone(),
                serving: serving_row,
                status,
                reason,
                release: instance.release.clone(),
                schema_version: instance.schema_version,
                started_at: Some(instance.started_at),
                last_seen: Some(instance.last_seen),
                leader: live
                    .iter()
                    .any(|other| other.node_id == instance.node_id && other.leader),
                registers_trunks: instance.registers_trunks,
                cluster_address: instance.cluster_address.clone(),
                trunks_owned: owned(&instance.node_id),
                here,
            }
        })
        .collect();

    // A serving node with no registry row (it has not registered yet, or its row was lost) is still a node
    // and still the one answering: shown from what it knows of itself, with no heartbeat to show.
    if !newest.contains_key(serving.as_str()) {
        nodes.push(NodeRow {
            node_id: serving.to_string(),
            serving: true,
            status: NodeStatus::Live,
            reason: None,
            release: serving_release.clone(),
            schema_version: serving_schema,
            started_at: None,
            last_seen: None,
            leader: false,
            registers_trunks: false,
            cluster_address: None,
            trunks_owned: owned(serving.as_str()),
            here: Some(local),
        });
    }
    nodes.sort_by(|first, second| first.node_id.cmp(&second.node_id));

    let mut lost: Vec<NodeRow> = down
        .iter()
        .map(|instance| NodeRow {
            node_id: instance.node_id.clone(),
            serving: false,
            status: NodeStatus::Down,
            reason: None,
            release: instance.release.clone(),
            schema_version: instance.schema_version,
            started_at: Some(instance.started_at),
            last_seen: Some(instance.last_seen),
            leader: false,
            registers_trunks: instance.registers_trunks,
            cluster_address: instance.cluster_address.clone(),
            trunks_owned: 0,
            here: None,
        })
        .collect();
    lost.sort_by(|first, second| first.node_id.cmp(&second.node_id));
    nodes.extend(lost);

    let count = |status: NodeStatus| nodes.iter().filter(|row| row.status == status).count();
    let totals = Totals {
        nodes: nodes.len(),
        live: count(NodeStatus::Live),
        unreachable: count(NodeStatus::Unreachable),
        down: count(NodeStatus::Down),
        calls_in_progress: nodes
            .iter()
            .filter_map(|row| row.here.as_ref())
            .map(|here| here.calls.in_progress)
            .sum(),
        trunks_owned: nodes.iter().map(|row| row.trunks_owned).sum(),
        partial: nodes
            .iter()
            .any(|row| row.status == NodeStatus::Unreachable),
    };
    ClusterOverview {
        serving_node: serving.to_string(),
        release: serving_release,
        schema_version: serving_schema,
        read_at,
        clustered: nodes.len() > 1,
        nodes,
        totals,
        mismatch,
    }
}

/// The releases and schemas the live processes run, when they are not all one of each.
fn mismatch_of(live: &[Instance]) -> Option<Mismatch> {
    let mut releases: Vec<String> = live
        .iter()
        .map(|instance| instance.release.clone())
        .collect();
    releases.sort();
    releases.dedup();
    let mut schema_versions: Vec<i32> = live
        .iter()
        .map(|instance| instance.schema_version)
        .collect();
    schema_versions.sort_unstable();
    schema_versions.dedup();
    (releases.len() > 1 || schema_versions.len() > 1).then_some(Mismatch {
        releases,
        schema_versions,
    })
}

/// The Overview's cluster panel: every node, the totals, and whether the nodes run one build.
///
/// Unavailable, rather than a single node posing as the cluster, when the registry or the trunk leases could
/// not be read: the page has other panels, and a half-read cluster is the thing this view must not show.
pub async fn cluster(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Reading<ClusterOverview>>> {
    let live = match instances::live(&state.database).await {
        Ok(live) => live,
        Err(error) => return Ok(Json(unreadable("the node registry", &error))),
    };
    let down = match instances::down(&state.database).await {
        Ok(down) => down,
        Err(error) => return Ok(Json(unreadable("the nodes that stopped", &error))),
    };
    let trunks_owned = match trunk_ownership::owned_counts(&state.database).await {
        Ok(counts) => counts,
        Err(error) => return Ok(Json(unreadable("the trunk leases", &error))),
    };
    // Asked before this node reads itself, so the slowest read is not the last: the others' answers are
    // gathered while nothing here is waiting on anything of its own.
    let asked = cluster_operator::fan_out(
        &state,
        |_| Some(cluster_operator::request("GET", ROUTE, "", Vec::new())),
        |body| serde_json::from_slice::<NodeHere>(body).map_err(|error| error.to_string()),
    )
    .await;
    let local = here(&state).await;
    Ok(Json(Reading::read(assemble(Inputs {
        serving: state.node.clone(),
        serving_release: state.release.to_owned(),
        serving_schema: latest_version(),
        read_at: jiff::Timestamp::now(),
        live,
        down,
        trunks_owned,
        local,
        asked,
    }))))
}

fn unreadable(what: &str, error: &dyn std::fmt::Display) -> Reading<ClusterOverview> {
    tracing::error!(%error, what, "the cluster overview could not be read");
    Reading::unavailable(format!("{what} could not be read: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> jiff::Timestamp {
        "2026-12-01T09:00:00Z"
            .parse::<jiff::Timestamp>()
            .expect("a timestamp")
            + jiff::SignedDuration::from_secs(seconds)
    }

    fn process(node: &str, release: &str, schema: i32, started: i64) -> Instance {
        Instance {
            id: format!("id-{node}-{started}"),
            node_id: node.to_owned(),
            release: release.to_owned(),
            schema_version: schema,
            started_at: at(started),
            last_seen: at(1000),
            leader: false,
            registers_trunks: true,
            cluster_address: Some("192.0.2.10".to_owned()),
        }
    }

    fn reporting(calls: u64) -> NodeHere {
        NodeHere {
            sip: SipHere {
                version: Reading::read("1.23.3".to_owned()),
                health: Reading::read(Health {
                    status: "ok".to_owned(),
                    uptime_seconds: 60,
                }),
                draining: Reading::read(false),
            },
            media: Reading::not_configured(),
            calls: CallsHere {
                configured: true,
                connected: true,
                in_progress: calls,
            },
        }
    }

    fn inputs(live: Vec<Instance>, down: Vec<Instance>, asked: Fanout<NodeHere>) -> Inputs {
        Inputs {
            serving: NodeId::parse("node-a").expect("node id"),
            serving_release: "1.0.15".to_owned(),
            serving_schema: 130,
            read_at: at(1010),
            live,
            down,
            trunks_owned: BTreeMap::from([("node-a".to_owned(), 2), ("node-b".to_owned(), 1)]),
            local: reporting(3),
            asked,
        }
    }

    fn answered(node: &str, here: NodeHere) -> (NodeId, NodeHere) {
        (NodeId::parse(node).expect("node id"), here)
    }

    fn nobody_asked() -> Fanout<NodeHere> {
        Fanout {
            answers: Vec::new(),
            unreachable: Vec::new(),
        }
    }

    fn row<'a>(overview: &'a ClusterOverview, node: &str) -> &'a NodeRow {
        overview
            .nodes
            .iter()
            .find(|row| row.node_id == node)
            .expect("a row for the node")
    }

    #[test]
    fn each_node_is_one_row_with_its_own_calls_and_trunks_and_the_totals_add_them_up() {
        let overview = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-b", "1.0.15", 130, 5),
            ],
            Vec::new(),
            Fanout {
                answers: vec![answered("node-b", reporting(4))],
                unreachable: Vec::new(),
            },
        ));
        assert_eq!(overview.nodes.len(), 2);
        let a = row(&overview, "node-a");
        assert!(a.serving);
        assert_eq!(a.here.as_ref().expect("here").calls.in_progress, 3);
        assert_eq!(a.trunks_owned, 2);
        let b = row(&overview, "node-b");
        assert!(!b.serving);
        assert_eq!(b.status, NodeStatus::Live);
        assert_eq!(b.here.as_ref().expect("here").calls.in_progress, 4);
        assert_eq!(b.trunks_owned, 1);
        assert_eq!(overview.totals.calls_in_progress, 7);
        assert_eq!(overview.totals.trunks_owned, 3);
        assert_eq!((overview.totals.live, overview.totals.nodes), (2, 2));
        assert!(!overview.totals.partial);
        assert!(overview.clustered);
        assert_eq!(overview.serving_node, "node-a");
    }

    #[test]
    fn a_release_or_schema_that_differs_is_a_mismatch_and_matching_nodes_are_not() {
        let matching = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-b", "1.0.15", 130, 5),
            ],
            Vec::new(),
            nobody_asked(),
        ));
        assert_eq!(matching.mismatch, None, "the positive control");

        let release = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-b", "1.0.14", 130, 5),
            ],
            Vec::new(),
            nobody_asked(),
        ));
        assert_eq!(
            release.mismatch,
            Some(Mismatch {
                releases: vec!["1.0.14".to_owned(), "1.0.15".to_owned()],
                schema_versions: vec![130],
            })
        );

        let schema = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-b", "1.0.15", 129, 5),
            ],
            Vec::new(),
            nobody_asked(),
        ));
        assert_eq!(
            schema.mismatch.expect("a schema mismatch").schema_versions,
            vec![129, 130]
        );
    }

    #[test]
    fn an_old_process_draining_beside_the_new_one_of_the_same_node_is_a_mismatch() {
        let overview = assemble(inputs(
            vec![
                process("node-a", "1.0.14", 130, 0),
                process("node-a", "1.0.15", 130, 500),
            ],
            Vec::new(),
            nobody_asked(),
        ));
        assert!(overview.mismatch.is_some());
        assert_eq!(overview.nodes.len(), 1, "still one row for the one node");
        assert_eq!(
            row(&overview, "node-a").release,
            "1.0.15",
            "the newest process"
        );
    }

    #[test]
    fn a_node_that_did_not_answer_is_unreachable_with_its_reason_and_the_totals_say_they_are_short()
    {
        let overview = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-b", "1.0.15", 130, 5),
            ],
            Vec::new(),
            Fanout {
                answers: Vec::new(),
                unreachable: vec![Unreachable {
                    node: "node-b".to_owned(),
                    reason: "it did not answer within 4s".to_owned(),
                }],
            },
        ));
        let b = row(&overview, "node-b");
        assert_eq!(b.status, NodeStatus::Unreachable);
        assert_eq!(b.reason.as_deref(), Some("it did not answer within 4s"));
        assert!(b.here.is_none());
        // What the database knows of it is still shown.
        assert_eq!(b.trunks_owned, 1);
        assert_eq!(overview.totals.unreachable, 1);
        assert!(overview.totals.partial);
        assert_eq!(overview.totals.calls_in_progress, 3, "only what reported");
    }

    #[test]
    fn a_live_node_nobody_asked_is_unreachable_and_says_why_rather_than_passing_as_answered() {
        // The serving node has no cluster address, so the fan-out asks nobody and names nobody.
        let overview = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-b", "1.0.15", 130, 5),
            ],
            Vec::new(),
            nobody_asked(),
        ));
        let b = row(&overview, "node-b");
        assert_eq!(b.status, NodeStatus::Unreachable);
        assert!(
            b.reason
                .as_deref()
                .expect("a reason")
                .contains("cluster address")
        );
    }

    #[test]
    fn a_stale_node_is_down_and_never_counted_among_the_live_or_the_mismatch() {
        let mut lost = process("node-c", "1.0.9", 120, 0);
        lost.last_seen = at(100);
        let overview = assemble(inputs(
            vec![process("node-a", "1.0.15", 130, 0)],
            vec![lost],
            nobody_asked(),
        ));
        let c = row(&overview, "node-c");
        assert_eq!(c.status, NodeStatus::Down);
        assert!(c.here.is_none());
        assert_eq!(c.last_seen, Some(at(100)));
        assert_eq!(overview.totals.down, 1);
        assert_eq!(overview.totals.live, 1);
        // Its old release is history, not a half-done upgrade.
        assert_eq!(overview.mismatch, None);
        assert!(overview.clustered);
        // Down nodes come after the live ones.
        assert_eq!(overview.nodes.last().expect("a node").node_id, "node-c");
        // The positive control: the same cluster with the node fresh has no down node.
        let fresh = assemble(inputs(
            vec![
                process("node-a", "1.0.15", 130, 0),
                process("node-c", "1.0.15", 130, 0),
            ],
            Vec::new(),
            Fanout {
                answers: vec![answered("node-c", reporting(0))],
                unreachable: Vec::new(),
            },
        ));
        assert_eq!(fresh.totals.down, 0);
        assert_eq!(row(&fresh, "node-c").status, NodeStatus::Live);
    }

    #[test]
    fn a_single_node_is_not_clustered_and_a_serving_node_with_no_registry_row_still_shows() {
        let overview = assemble(inputs(Vec::new(), Vec::new(), nobody_asked()));
        assert!(!overview.clustered);
        assert_eq!(overview.nodes.len(), 1);
        let only = &overview.nodes[0];
        assert!(only.serving);
        assert_eq!(only.release, "1.0.15");
        assert_eq!(only.started_at, None);
        assert_eq!(overview.mismatch, None);
        assert_eq!(overview.totals.calls_in_progress, 3);
    }

    #[test]
    fn the_leader_is_the_node_whose_process_holds_the_lease() {
        let mut leading = process("node-b", "1.0.15", 130, 5);
        leading.leader = true;
        let overview = assemble(inputs(
            vec![process("node-a", "1.0.15", 130, 0), leading],
            Vec::new(),
            nobody_asked(),
        ));
        assert!(row(&overview, "node-b").leader);
        assert!(!row(&overview, "node-a").leader);
    }

    #[test]
    fn siphon_sips_release_is_read_from_its_snapshot_and_its_absence_is_said() {
        let read = Reading::read(serde_json::json!({ "version": "1.23.3", "sip": {} }));
        assert_eq!(version_of(&read), Reading::read("1.23.3".to_owned()));
        let nameless = Reading::read(serde_json::json!({ "sip": {} }));
        assert!(version_of(&nameless).unavailable.is_some());
        let failed: Reading<serde_json::Value> = Reading::unavailable("it refused the token");
        assert_eq!(
            version_of(&failed).unavailable.as_deref(),
            Some("it refused the token")
        );
        let none: Reading<serde_json::Value> = Reading::not_configured();
        assert!(!version_of(&none).configured);
    }
}
