//! The operator's System > Logs, covering every node of a cluster.
//!
//! Each node keeps its own two logs: siphon-pbx's in a ring in its process ([`LogRing`]), siphon-sip's in the
//! rings of the siphon-sip beside it (read over its admin API). The operator should not have to know which
//! node served the request to read them, so the node that is asked reads its own and asks every other live
//! member for theirs ([`crate::cluster_operator::fan_out`], signed under the cluster key), then merges the
//! pages into one stream ordered by time with each line labelled by its node. A node that does not answer is
//! **named** in the response; a single node with no cluster address answers as it always did, labelled with
//! its own node id.
//!
//! # The cursor
//!
//! Paging and following need a position, and a position only means something per node: each node numbers its
//! own lines (`seq`, from 0, restarting with the process) and two nodes' numbers say nothing about each
//! other. So the cursor the API hands out is a map `node -> (epoch, seq)`, written as
//! `node:epoch:seq,node:epoch:seq`. `epoch` says which run of that node the `seq` belongs to: siphon-pbx's
//! ring records when it began; siphon-sip does not number its runs, so it is derived from the uptime its
//! health reports (start time, to the second). A node whose epoch differs from the cursor's, or whose newest
//! `seq` is below the cursor's, has restarted: the response says so (`restarted`) and starts that node over
//! instead of misreading a reset sequence as "nothing new" until it overtakes the old one.
//!
//! * No cursor: the newest page. `older` is the cursor for the page before it, `newest` the one to follow from.
//! * `before=<older>`: the page before. Only nodes that have more are asked.
//! * `after=<newest>`: what is new since. siphon-sip's admin log offers `before` and no forward cursor, so
//!   following re-reads each node's newest page and drops what the cursor already covers by `seq`; a node
//!   that logged more than a page since the last read is listed in `gaps`.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::instances::NodeId;
use siphon_pbx_core::system::logs;
use siphon_pbx_core::system::sip_admin::{self, MAX_LOG_RECORDS};

use crate::AppState;
use crate::cluster_operator::{self, Unreachable};
use crate::error::ApiError;
use crate::routes::operator_system::Reading;

/// How many merged lines one response carries at most.
pub(crate) const PAGE_RECORDS: usize = MAX_LOG_RECORDS;

/// How far apart two readings of the same siphon-sip's start time may be and still be the same run: its
/// uptime is whole seconds and each reading adds the time the request took.
const SIP_EPOCH_TOLERANCE_MS: i64 = 5_000;

/// The longest cursor accepted, and the most nodes in one: a cursor is a map of at most a cluster's nodes.
const MAX_CURSOR_BYTES: usize = 8 * 1024;

/// Which of a node's two logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Sip,
    Pbx,
}

impl Source {
    fn route(self) -> &'static str {
        match self {
            Self::Sip => "logs/sip",
            Self::Pbx => "logs/pbx",
        }
    }

    fn epoch_tolerance_ms(self) -> i64 {
        match self {
            Self::Sip => SIP_EPOCH_TOLERANCE_MS,
            Self::Pbx => 0,
        }
    }
}

/// One line of either log, from one node.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeRecord {
    /// The node that logged it.
    pub node: String,
    /// Its position in that node's log. Meaningful only with `node`.
    pub seq: u64,
    pub timestamp_ms: u64,
    pub level: String,
    pub target: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<(String, String)>,
}

impl NodeRecord {
    fn from_pbx(node: &str, record: logs::LogRecord) -> Self {
        Self {
            node: node.to_owned(),
            seq: record.seq,
            timestamp_ms: record.timestamp_ms,
            level: record.level,
            target: record.target,
            message: record.message,
            call_id: record.call_id,
            fields: record.fields,
        }
    }

    fn from_sip(node: &str, record: sip_admin::LogRecord) -> Self {
        Self {
            node: node.to_owned(),
            seq: record.seq,
            timestamp_ms: record.timestamp_ms,
            level: record.level,
            target: record.target,
            message: record.message,
            call_id: record.call_id,
            fields: record.fields,
        }
    }
}

/// What a node says about its own siphon-sip log besides the lines.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SipDetail {
    /// How many records its siphon-sip holds across both rings.
    pub retained: usize,
    /// The lowest level it kept.
    pub retained_level: String,
    /// How many log-tail streams are attached to it.
    pub streams: usize,
}

/// What a node says about its own siphon-pbx log besides the lines.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PbxDetail {
    pub capacity: usize,
    /// How many records the ring has dropped to make room since that process started.
    pub dropped: u64,
}

/// One node's page of one log: what a node answers another, and what the local read produces.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodePage<D> {
    pub node: String,
    /// Which run of the node the `seq`s are in. Zero when it could not be told.
    pub epoch_ms: i64,
    pub reading: Reading<D>,
    /// Oldest first.
    pub records: Vec<NodeRecord>,
    /// There are older matching records this page does not hold.
    pub older: bool,
}

/// A node's reading of its own log, with its node.
#[derive(Debug, Clone, Serialize)]
pub struct NodeReading<D> {
    pub node: String,
    pub reading: Reading<D>,
}

/// The cluster's log: every node's lines merged by time, and what the reader needs to page and follow.
#[derive(Debug, Clone, Serialize)]
pub struct ClusterLog<D> {
    /// Oldest first, across nodes.
    pub records: Vec<NodeRecord>,
    /// Each node that answered, with what it said about its log.
    pub nodes: Vec<NodeReading<D>>,
    /// Members that did not answer, so their lines are not in `records`.
    pub unreachable: Vec<Unreachable>,
    /// Nodes whose log started over since the cursor was handed out.
    pub restarted: Vec<String>,
    /// Nodes that may have logged more since the cursor than one page holds, so lines are missing.
    pub gaps: Vec<String>,
    /// The cursor for the page before this one; absent when no node has more.
    pub older: Option<String>,
    /// The cursor to follow from; absent when answering a request for older lines.
    pub newest: Option<String>,
}

/// A node's place in its log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Position {
    epoch_ms: i64,
    seq: u64,
}

/// A position per node. See the module documentation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Cursor(BTreeMap<String, Position>);

impl Cursor {
    pub(crate) fn parse(text: &str) -> Result<Self, ApiError> {
        let refuse = || {
            ApiError::invalid(
                "that is not a log cursor; use one the log itself returned (`older` or `newest`)",
            )
        };
        if text.len() > MAX_CURSOR_BYTES {
            return Err(refuse());
        }
        let mut positions = BTreeMap::new();
        for entry in text.split(',').filter(|entry| !entry.is_empty()) {
            let mut parts = entry.splitn(3, ':');
            let (Some(node), Some(epoch), Some(seq)) = (parts.next(), parts.next(), parts.next())
            else {
                return Err(refuse());
            };
            NodeId::parse(node).map_err(|_| refuse())?;
            let position = Position {
                epoch_ms: epoch.parse().map_err(|_| refuse())?,
                seq: seq.parse().map_err(|_| refuse())?,
            };
            positions.insert(node.to_owned(), position);
        }
        Ok(Self(positions))
    }

    fn render(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        Some(
            self.0
                .iter()
                .map(|(node, position)| format!("{node}:{}:{}", position.epoch_ms, position.seq))
                .collect::<Vec<_>>()
                .join(","),
        )
    }

    fn get(&self, node: &str) -> Option<Position> {
        self.0.get(node).copied()
    }
}

/// What a reader asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mode {
    Newest,
    Older(Cursor),
    Follow(Cursor),
}

/// One request for the cluster's log.
#[derive(Debug, Clone)]
pub(crate) struct LogRequest {
    pub level: Option<String>,
    pub only: Option<NodeId>,
    pub mode: Mode,
}

impl LogRequest {
    pub(crate) fn parse(
        level: Option<&str>,
        node: Option<&str>,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Result<Self, ApiError> {
        let mode = match (before, after) {
            (None, None) => Mode::Newest,
            (Some(before), None) => Mode::Older(Cursor::parse(before)?),
            (None, Some(after)) => Mode::Follow(Cursor::parse(after)?),
            (Some(_), Some(_)) => {
                return Err(ApiError::invalid(
                    "ask for the lines before a cursor or after one, not both",
                ));
            }
        };
        let only = match node.map(str::trim).filter(|node| !node.is_empty()) {
            Some(node) => {
                Some(NodeId::parse(node).map_err(|error| ApiError::invalid(error.to_string()))?)
            }
            None => None,
        };
        Ok(Self {
            // A level is a word. Anything else is left off, which admits every level: the safe direction,
            // the same one an unrecognised level has always rounded to.
            level: level
                .map(str::trim)
                .filter(|level| !level.is_empty() && level.chars().all(|c| c.is_ascii_alphabetic()))
                .map(str::to_owned),
            only,
            mode,
        })
    }
}

fn same_epoch(first: i64, second: i64, tolerance_ms: i64) -> bool {
    first == 0 || second == 0 || (first - second).abs() <= tolerance_ms
}

/// This node's page of siphon-pbx's own log below `before`.
pub(crate) fn local_pbx(
    state: &AppState,
    level: Option<&str>,
    before: Option<u64>,
) -> NodePage<PbxDetail> {
    let node = state.node.to_string();
    let page = state.log_ring.page(level, before, PAGE_RECORDS);
    NodePage {
        epoch_ms: page.epoch_ms,
        reading: Reading::read(PbxDetail {
            capacity: page.capacity,
            dropped: page.dropped,
        }),
        records: page
            .records
            .into_iter()
            .map(|record| NodeRecord::from_pbx(&node, record))
            .collect(),
        older: page.older,
        node,
    }
}

/// This node's page of its siphon-sip's log below `before`.
pub(crate) async fn local_sip(
    state: &AppState,
    level: Option<&str>,
    before: Option<u64>,
) -> NodePage<SipDetail> {
    let node = state.node.to_string();
    let unread = |node: String, reading| NodePage {
        node,
        epoch_ms: 0,
        reading,
        records: Vec::new(),
        older: false,
    };
    let Some(admin) = &state.sip_admin else {
        return unread(node, Reading::not_configured());
    };
    let log = match admin.retained_log(level, before).await {
        Ok(log) => log,
        Err(error) => return unread(node, Reading::unavailable(error)),
    };
    // siphon-sip does not number its runs, so the start is what its uptime says it is. A health that cannot
    // be read leaves the epoch unknown, which a cursor then judges by `seq` alone.
    let epoch_ms = match admin.health().await {
        Ok(health) => {
            let started = jiff::Timestamp::now().as_millisecond()
                - i64::try_from(health.uptime_seconds)
                    .unwrap_or(i64::MAX / 1_000)
                    .saturating_mul(1_000);
            started.max(1)
        }
        Err(_) => 0,
    };
    NodePage {
        epoch_ms,
        reading: Reading::read(SipDetail {
            retained: log.retained,
            retained_level: log.retained_level,
            streams: log.streams,
        }),
        records: log
            .records
            .into_iter()
            .map(|record| NodeRecord::from_sip(&node, record))
            .collect(),
        older: log.truncated,
        node,
    }
}

/// Every node's page, merged. `local` reads this node's own page below a `seq`.
pub(crate) async fn gather<D, F, Fut>(
    state: &AppState,
    source: Source,
    request: &LogRequest,
    local: F,
) -> ClusterLog<D>
where
    D: Serialize + DeserializeOwned,
    F: Fn(Option<u64>) -> Fut,
    Fut: Future<Output = NodePage<D>>,
{
    let wanted = |node: &str| {
        request
            .only
            .as_ref()
            .is_none_or(|only| only.as_str() == node)
    };
    // What to ask a node below: nothing for the newest page and for following, and for the page before one,
    // where that node's cursor stands. `None` is a node the cursor has nothing more for, which is not asked.
    let before_for = |node: &str| -> Option<Option<u64>> {
        match &request.mode {
            Mode::Older(cursor) => cursor.get(node).map(|position| Some(position.seq)),
            Mode::Newest | Mode::Follow(_) => Some(None),
        }
    };
    let mut pages: Vec<NodePage<D>> = Vec::new();
    if wanted(state.node.as_str())
        && let Some(before) = before_for(state.node.as_str())
    {
        let mut page = local(before).await;
        page.node = state.node.to_string();
        pages.push(page);
    }
    let from_others = cluster_operator::fan_out(
        state,
        |node| {
            if !wanted(node.as_str()) {
                return None;
            }
            let before = before_for(node.as_str())?;
            let mut query = String::new();
            if let Some(level) = &request.level {
                query.push_str(&format!("level={level}"));
            }
            if let Some(before) = before {
                if !query.is_empty() {
                    query.push('&');
                }
                query.push_str(&format!("before={before}"));
            }
            Some(cluster_operator::request(
                "GET",
                source.route(),
                &query,
                Vec::new(),
            ))
        },
        |body| serde_json::from_slice::<NodePage<D>>(body).map_err(|error| error.to_string()),
    )
    .await;
    let mut unreachable = from_others.unreachable;
    for (node, mut page) in from_others.answers {
        // The node that was asked is the node it is, whatever the answer calls itself.
        page.node = node.to_string();
        for record in &mut page.records {
            record.node = node.to_string();
        }
        page.records.sort_by_key(|record| record.seq);
        if page.records.len() > PAGE_RECORDS {
            let over = page.records.len() - PAGE_RECORDS;
            page.records.drain(..over);
            page.older = true;
        }
        pages.push(page);
    }
    if let Some(only) = &request.only {
        let named = only.as_str();
        if pages.iter().all(|page| page.node != named)
            && unreachable.iter().all(|entry| entry.node != named)
            && !matches!(&request.mode, Mode::Older(cursor) if cursor.get(named).is_none())
        {
            unreachable.push(cluster_operator::not_a_live_member(named));
        }
    }
    assemble(
        &request.mode,
        source.epoch_tolerance_ms(),
        pages,
        unreachable,
    )
}

/// The k-way merge of per-node lists, each already in `seq` order, by time and then node. Merging rather
/// than sorting keeps each node's own order even when its clock stepped back.
fn merge(per_node: Vec<Vec<NodeRecord>>) -> Vec<NodeRecord> {
    let mut queues: Vec<VecDeque<NodeRecord>> = per_node.into_iter().map(VecDeque::from).collect();
    let mut merged = Vec::with_capacity(queues.iter().map(VecDeque::len).sum());
    loop {
        let next = queues
            .iter()
            .enumerate()
            .filter_map(|(index, queue)| queue.front().map(|record| (index, record)))
            .min_by(|(_, first), (_, second)| {
                first
                    .timestamp_ms
                    .cmp(&second.timestamp_ms)
                    .then_with(|| first.node.cmp(&second.node))
            })
            .map(|(index, _)| index);
        let Some(index) = next else {
            break;
        };
        if let Some(record) = queues[index].pop_front() {
            merged.push(record);
        }
    }
    merged
}

/// One node's lines after the cursor was applied.
struct Kept {
    node: String,
    epoch_ms: i64,
    records: Vec<NodeRecord>,
    older: bool,
    sent_before: Option<u64>,
}

/// Apply the cursor to each node's page and merge them. No I/O: everything the cursor means is decided here.
pub(crate) fn assemble<D>(
    mode: &Mode,
    epoch_tolerance_ms: i64,
    mut pages: Vec<NodePage<D>>,
    unreachable: Vec<Unreachable>,
) -> ClusterLog<D> {
    pages.sort_by(|first, second| first.node.cmp(&second.node));
    let mut restarted = Vec::new();
    let mut gaps = Vec::new();
    let mut newest = Cursor::default();
    let mut nodes = Vec::new();
    let mut kept = Vec::new();
    for page in pages {
        let NodePage {
            node,
            epoch_ms,
            reading,
            mut records,
            older,
        } = page;
        let fetched_first = records.first().map(|record| record.seq);
        let fetched_last = records.last().map(|record| record.seq);
        let position = match mode {
            Mode::Newest => None,
            Mode::Older(cursor) | Mode::Follow(cursor) => cursor.get(&node),
        };
        let same_run = position
            .is_none_or(|position| same_epoch(position.epoch_ms, epoch_ms, epoch_tolerance_ms));
        let mut sent_before = None;
        match mode {
            Mode::Newest => {
                if let Some(seq) = fetched_last {
                    newest.0.insert(node.clone(), Position { epoch_ms, seq });
                }
            }
            Mode::Older(_) => {
                sent_before = position.map(|position| position.seq);
                if !same_run {
                    restarted.push(node.clone());
                    records.clear();
                }
            }
            Mode::Follow(_) => match position {
                Some(position) => {
                    let rewound = fetched_last.is_some_and(|seq| seq < position.seq);
                    if !same_run || rewound {
                        restarted.push(node.clone());
                        if let Some(seq) = fetched_last {
                            newest.0.insert(node.clone(), Position { epoch_ms, seq });
                        }
                    } else {
                        if older && fetched_first.is_some_and(|seq| seq > position.seq) {
                            gaps.push(node.clone());
                        }
                        records.retain(|record| record.seq > position.seq);
                        let seq = fetched_last.map_or(position.seq, |seq| seq.max(position.seq));
                        newest.0.insert(
                            node.clone(),
                            Position {
                                epoch_ms: if epoch_ms == 0 {
                                    position.epoch_ms
                                } else {
                                    epoch_ms
                                },
                                seq,
                            },
                        );
                    }
                }
                None => {
                    if let Some(seq) = fetched_last {
                        newest.0.insert(node.clone(), Position { epoch_ms, seq });
                    }
                }
            },
        }
        nodes.push(NodeReading {
            node: node.clone(),
            reading,
        });
        kept.push(Kept {
            node,
            epoch_ms,
            records,
            older,
            sent_before,
        });
    }

    // A node that could not be asked keeps the place the cursor had for it, so what it logged meanwhile is
    // read when it answers again.
    let carried = |node: &str| match mode {
        Mode::Newest => None,
        Mode::Older(cursor) | Mode::Follow(cursor) => cursor.get(node),
    };
    let mut older_cursor = Cursor::default();
    let records = match mode {
        Mode::Follow(_) => {
            for entry in &unreachable {
                if let Some(position) = carried(&entry.node) {
                    newest.0.insert(entry.node.clone(), position);
                }
            }
            merge(kept.into_iter().map(|kept| kept.records).collect())
        }
        Mode::Newest | Mode::Older(_) => {
            for entry in &unreachable {
                if let Some(position) = carried(&entry.node)
                    && matches!(mode, Mode::Older(_))
                {
                    older_cursor.0.insert(entry.node.clone(), position);
                }
            }
            let merged = merge(
                kept.iter()
                    .map(|kept| kept.records.clone())
                    .collect::<Vec<_>>(),
            );
            let over = merged.len().saturating_sub(PAGE_RECORDS);
            let mut cut: BTreeMap<&str, usize> = BTreeMap::new();
            for record in &merged[..over] {
                *cut.entry(record.node.as_str()).or_default() += 1;
            }
            for kept in &kept {
                let cut = cut.get(kept.node.as_str()).copied().unwrap_or(0);
                let returned = kept.records.len() - cut;
                let before = if returned > 0 && (kept.older || cut > 0) {
                    kept.records.get(cut).map(|record| record.seq)
                } else if returned == 0 && !kept.records.is_empty() {
                    kept.records.last().map(|record| record.seq + 1)
                } else if kept.records.is_empty() && kept.older {
                    kept.sent_before
                } else {
                    None
                };
                if let Some(seq) = before {
                    older_cursor.0.insert(
                        kept.node.clone(),
                        Position {
                            epoch_ms: kept.epoch_ms,
                            seq,
                        },
                    );
                }
            }
            merged[over..].to_vec()
        }
    };
    ClusterLog {
        records,
        nodes,
        unreachable,
        restarted,
        gaps,
        older: older_cursor.render(),
        // An empty cursor still comes back as one (`after=` with nothing), or the reader could not tell
        // "follow from nothing" from "no cursor".
        newest: match mode {
            Mode::Older(_) => None,
            Mode::Newest | Mode::Follow(_) => Some(newest.render().unwrap_or_default()),
        },
    }
}

/// Only what another live member's signature over exactly this request asks for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HereQuery {
    #[serde(default)]
    level: Option<String>,
    #[serde(default)]
    before: Option<u64>,
}

fn level_of(query: &HereQuery) -> Option<&str> {
    query
        .level
        .as_deref()
        .filter(|level| !level.is_empty() && level.chars().all(|c| c.is_ascii_alphabetic()))
}

/// Another node asks for this one's siphon-sip log.
pub async fn sip_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<HereQuery>,
) -> Result<Json<NodePage<SipDetail>>, StatusCode> {
    cluster_operator::verify(&state, &headers, "GET", &uri, &[]).await?;
    Ok(Json(
        local_sip(&state, level_of(&query), query.before).await,
    ))
}

/// Another node asks for this one's siphon-pbx log.
pub async fn pbx_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<HereQuery>,
) -> Result<Json<NodePage<PbxDetail>>, StatusCode> {
    cluster_operator::verify(&state, &headers, "GET", &uri, &[]).await?;
    Ok(Json(local_pbx(&state, level_of(&query), query.before)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(node: &str, seq: u64, timestamp_ms: u64) -> NodeRecord {
        NodeRecord {
            node: node.to_owned(),
            seq,
            timestamp_ms,
            level: "INFO".to_owned(),
            target: "test".to_owned(),
            message: format!("{node} {seq}"),
            call_id: None,
            fields: Vec::new(),
        }
    }

    fn page(node: &str, epoch_ms: i64, records: Vec<NodeRecord>, older: bool) -> NodePage<()> {
        NodePage {
            node: node.to_owned(),
            epoch_ms,
            reading: Reading::read(()),
            records,
            older,
        }
    }

    fn messages(log: &ClusterLog<()>) -> Vec<String> {
        log.records
            .iter()
            .map(|record| record.message.clone())
            .collect()
    }

    #[test]
    fn nodes_lines_are_merged_by_time_and_each_nodes_own_order_survives_a_clock_that_stepped_back()
    {
        let log = assemble(
            &Mode::Newest,
            0,
            vec![
                // Node b's clock stepped back between its second and third line: its own order is kept.
                page(
                    "b",
                    1,
                    vec![
                        record("b", 0, 150),
                        record("b", 1, 400),
                        record("b", 2, 300),
                    ],
                    false,
                ),
                page(
                    "a",
                    1,
                    vec![record("a", 0, 100), record("a", 1, 350)],
                    false,
                ),
            ],
            Vec::new(),
        );
        assert_eq!(messages(&log), vec!["a 0", "b 0", "a 1", "b 1", "b 2"]);
        assert_eq!(log.newest.as_deref(), Some("a:1:1,b:1:2"));
        assert_eq!(log.older, None, "neither node has more");
    }

    #[test]
    fn a_page_cut_from_the_merged_stream_leaves_each_node_a_cursor_for_exactly_what_was_cut() {
        // Node a has the older half of the time range, b the newer: the cut takes only a's oldest lines.
        let a: Vec<_> = (0..PAGE_RECORDS as u64)
            .map(|seq| record("a", seq, seq))
            .collect();
        let b: Vec<_> = (0..10).map(|seq| record("b", seq, 10_000 + seq)).collect();
        let log = assemble(
            &Mode::Newest,
            0,
            vec![page("a", 1, a, true), page("b", 1, b, false)],
            Vec::new(),
        );
        assert_eq!(log.records.len(), PAGE_RECORDS);
        assert_eq!(
            log.records[0].message, "a 10",
            "the oldest ten of a were cut"
        );
        // Newest is the newest fetched per node, so following does not re-send what was cut.
        assert_eq!(log.newest, Some(format!("a:1:{},b:1:9", PAGE_RECORDS - 1)));
        // a has more (cut here, and siphon had older); b has nothing below its first line.
        assert_eq!(log.older.as_deref(), Some("a:1:10"));

        // The page before, from that cursor: only a is asked about, and b is not in it.
        let Some(older) = log.older else {
            panic!("an older cursor");
        };
        let cursor = Cursor::parse(&older).expect("a cursor");
        let before_a: Vec<_> = (0..10).map(|seq| record("a", seq, seq)).collect();
        let earlier = assemble(
            &Mode::Older(cursor),
            0,
            vec![page("a", 1, before_a, false)],
            Vec::new(),
        );
        assert_eq!(earlier.records.len(), 10);
        assert_eq!(earlier.older, None, "that was the start");
        assert_eq!(earlier.newest, None, "an older page has no follow cursor");
    }

    #[test]
    fn a_page_cut_down_to_nothing_for_a_node_still_lets_it_be_paged_back_to() {
        let a: Vec<_> = (0..3).map(|seq| record("a", seq, seq)).collect();
        let b: Vec<_> = (0..PAGE_RECORDS as u64)
            .map(|seq| record("b", seq, 1_000 + seq))
            .collect();
        let log = assemble(
            &Mode::Newest,
            0,
            vec![page("a", 1, a, false), page("b", 1, b, false)],
            Vec::new(),
        );
        assert!(log.records.iter().all(|record| record.node == "b"));
        // All of a's lines were cut, so the page before starts just above its newest: it re-reads them.
        assert_eq!(log.older.as_deref(), Some("a:1:3"));
        assert_eq!(log.newest.as_deref(), Some("a:1:2,b:1:511"));
    }

    #[test]
    fn a_node_whose_epoch_changed_is_started_over_when_following_and_is_given_nothing_older() {
        let cursor = Cursor::parse("a:100:5,b:100:5").expect("a cursor");
        let log = assemble(
            &Mode::Follow(cursor.clone()),
            0,
            vec![
                // Restarted: a different epoch, and a seq (0) below the cursor's.
                page("a", 200, vec![record("a", 0, 900)], false),
                // The same run, one new line.
                page(
                    "b",
                    100,
                    vec![record("b", 5, 800), record("b", 6, 850)],
                    false,
                ),
            ],
            Vec::new(),
        );
        assert_eq!(messages(&log), vec!["b 6", "a 0"]);
        assert_eq!(log.restarted, vec!["a"]);
        assert_eq!(log.newest.as_deref(), Some("a:200:0,b:100:6"));
        // Same seq space but a different epoch is a restart too (the new run has already passed the old
        // number), which a seq comparison alone could not see.
        let overtaken = assemble(
            &Mode::Follow(cursor.clone()),
            0,
            vec![page("a", 200, vec![record("a", 7, 900)], false)],
            Vec::new(),
        );
        assert_eq!(overtaken.restarted, vec!["a"]);
        assert_eq!(messages(&overtaken), vec!["a 7"]);
        // And paging back across a restart gives nothing, not the new run's lines under the old numbers.
        let older = assemble(
            &Mode::Older(cursor),
            0,
            vec![page("a", 200, vec![record("a", 0, 900)], false)],
            Vec::new(),
        );
        assert_eq!(older.restarted, vec!["a"]);
        assert!(older.records.is_empty());
    }

    #[test]
    fn an_epoch_within_the_tolerance_is_the_same_run_and_an_unknown_one_is_judged_by_seq() {
        let cursor = Cursor::parse("a:100000:5").expect("a cursor");
        let same = assemble(
            &Mode::Follow(cursor.clone()),
            5_000,
            vec![page("a", 102_000, vec![record("a", 6, 1)], false)],
            Vec::new(),
        );
        assert!(
            same.restarted.is_empty(),
            "two seconds of jitter is not a restart"
        );
        assert_eq!(messages(&same), vec!["a 6"]);
        let far = assemble(
            &Mode::Follow(cursor.clone()),
            5_000,
            vec![page("a", 160_000, vec![record("a", 6, 1)], false)],
            Vec::new(),
        );
        assert_eq!(far.restarted, vec!["a"]);
        let unknown = assemble(
            &Mode::Follow(cursor),
            5_000,
            vec![page("a", 0, vec![record("a", 6, 1)], false)],
            Vec::new(),
        );
        assert!(unknown.restarted.is_empty());
        assert_eq!(unknown.newest.as_deref(), Some("a:100000:6"));
    }

    #[test]
    fn following_says_when_a_whole_page_is_new_and_there_was_more_behind_it() {
        let cursor = Cursor::parse("a:1:5").expect("a cursor");
        let records: Vec<_> = (100..110).map(|seq| record("a", seq, seq)).collect();
        let log = assemble(
            &Mode::Follow(cursor.clone()),
            0,
            vec![page("a", 1, records.clone(), true)],
            Vec::new(),
        );
        assert_eq!(log.gaps, vec!["a"]);
        // The positive control: the same page with nothing behind it is not a gap.
        let log = assemble(
            &Mode::Follow(cursor),
            0,
            vec![page("a", 1, records, false)],
            Vec::new(),
        );
        assert!(log.gaps.is_empty());
    }

    #[test]
    fn a_node_that_could_not_be_asked_keeps_its_place_in_both_cursors() {
        let unreachable = vec![Unreachable {
            node: "b".to_owned(),
            reason: "it timed out".to_owned(),
        }];
        let following = assemble(
            &Mode::Follow(Cursor::parse("a:1:5,b:1:9").expect("a cursor")),
            0,
            vec![page("a", 1, vec![record("a", 6, 1)], false)],
            unreachable.clone(),
        );
        assert_eq!(following.newest.as_deref(), Some("a:1:6,b:1:9"));
        assert_eq!(following.unreachable, unreachable);
        let paging = assemble(
            &Mode::Older(Cursor::parse("a:1:5,b:1:9").expect("a cursor")),
            0,
            vec![page("a", 1, vec![record("a", 4, 1)], true)],
            unreachable,
        );
        assert_eq!(paging.older.as_deref(), Some("a:1:4,b:1:9"));
    }

    #[test]
    fn a_cursor_is_written_and_read_back_and_anything_else_is_refused() {
        let cursor = Cursor::parse("node-a:1759000000000:12,node-b.2:5:0").expect("a cursor");
        assert_eq!(
            cursor.render().as_deref(),
            Some("node-a:1759000000000:12,node-b.2:5:0")
        );
        assert_eq!(Cursor::parse("").expect("empty"), Cursor::default());
        for bad in ["a", "a:1", "a:x:1", "a:1:x", "a:1:-1", ":1:1", "a b:1:1"] {
            assert!(Cursor::parse(bad).is_err(), "{bad}");
        }
        assert!(Cursor::parse(&"a:1:1,".repeat(MAX_CURSOR_BYTES)).is_err());
    }
}
