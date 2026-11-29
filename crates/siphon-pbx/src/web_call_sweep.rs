//! Keeping the web-call table honest: the calls of processes that are no longer running, the calls a running
//! process no longer carries, and rows past their retention.
//!
//! A web call's token is `used` while its call is up, and that is what the organisation's concurrency limit
//! counts, so a call that ends without anyone releasing it would hold a slot for ever. The actor releases its
//! own token when it ends (`siphon_pbx_control::web_call::serve`); this module covers what the actor cannot:
//! a process that died with calls up.

use std::sync::Arc;
use std::time::Duration;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::instances::{self, SharedNodeIdWatch};
use siphon_pbx_core::live_call_registry::LiveCallRegistry;
use siphon_pbx_core::live_calls::LiveCalls;
use siphon_pbx_core::{leader, web_calls};

/// How often the leader sweeps. Short, because a crashed node's calls hold their organisations' limits until
/// it runs.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// Release the web calls of processes that are no longer running. Run once at startup, before any call is
/// taken. A failure is logged and does not stop startup: the leader's sweep releases the same rows.
///
/// By process, never by node id: an old release draining after an upgrade in place shares this one's node id
/// and is still carrying calls, which are not this process's to release.
pub async fn reconcile(database: &Database) {
    match web_calls::reconcile_orphans(database, jiff::Timestamp::now()).await {
        Ok(0) => {}
        Ok(released) => tracing::warn!(
            released,
            "released the web calls of processes that are no longer running"
        ),
        Err(error) => tracing::error!(
            %error,
            "the web calls of processes that are no longer running could not be released"
        ),
    }
}

/// Sweep as the leader, for ever: release the web calls of a process that stopped beating, delete rows past their
/// retention.
pub fn sweep(
    database: Database,
    registration: instances::Registration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let turn =
                match web_calls::sweep(&database, &registration, jiff::Timestamp::now()).await {
                    Ok(Some(swept)) => {
                        if swept.released > 0 {
                            tracing::warn!(
                                released = swept.released,
                                "released the web calls of a process that stopped beating"
                            );
                        }
                        if swept.deleted > 0 {
                            tracing::info!(
                                deleted = swept.deleted,
                                "deleted web-call tokens past their retention"
                            );
                        }
                        leader::Turn::Ran
                    }
                    Ok(None) => leader::Turn::NotLeader,
                    Err(error) => {
                        tracing::warn!(%error, "the web-call table could not be swept");
                        leader::Turn::Failed
                    }
                };
            tokio::time::sleep(leader::wait_after(turn, SWEEP_EVERY)).await;
        }
    })
}

/// How often a node reconciles its own web calls. The same period as the leader's sweep.
const RECONCILE_EVERY: Duration = SWEEP_EVERY;

/// Release the web calls this process holds a slot for and none of its live calls answers to, once. Returns how many.
///
/// The first line of defence is the call's own actor releasing its token, retried; this is the second, for a
/// release that kept failing and an actor that died before reaching it, on a node that is still beating.
pub async fn reconcile_once(
    database: &Database,
    registration: &instances::Registration,
    registry: &LiveCallRegistry,
    counters: &LiveCalls,
    now: jiff::Timestamp,
) -> u64 {
    let node = &registration.node;
    match web_calls::reconcile_unattended(
        database,
        &registration.id,
        |sip_call_id| registry.contains(sip_call_id),
        now,
        web_calls::RECONCILE_GRACE,
    )
    .await
    {
        Ok(released) => {
            for call in &released {
                tracing::warn!(
                    node = %node,
                    web_call = call.id,
                    organisation = %call.tenant,
                    sip_call_id = call.sip_call_id.as_deref(),
                    "released a web call's token: no live call on this node answers to it"
                );
            }
            let count = u64::try_from(released.len()).unwrap_or(u64::MAX);
            counters.web_calls_reconciled(count);
            count
        }
        Err(error) => {
            tracing::error!(
                node = %node,
                %error,
                "this node's web calls could not be reconciled against its live calls"
            );
            0
        }
    }
}

/// Reconcile this process's own web calls against its live calls, and watch for another process sharing its
/// node id, for ever, at [`RECONCILE_EVERY`]. Runs on every process, leader or not.
///
/// Sharing a node id is expected while an upgrade in place drains and is harmless to the web calls (they
/// belong to a process, not a node). It is reported, with the gauge, only past
/// [`instances::SHARING_DRAIN_WINDOW`]: two real nodes on one id would stay, and would share one identity at
/// the media engine and in the registrar.
pub fn reconcile_periodically(
    database: Database,
    registration: instances::Registration,
    registry: Arc<LiveCallRegistry>,
    counters: Arc<LiveCalls>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut sharing = SharedNodeIdWatch::default();
        loop {
            tokio::time::sleep(RECONCILE_EVERY).await;
            reconcile_once(
                &database,
                &registration,
                &registry,
                &counters,
                jiff::Timestamp::now(),
            )
            .await;
            match instances::sharing_node_id(&database, &registration).await {
                Ok(others) => {
                    let reported = sharing.observe(others, jiff::Timestamp::now());
                    counters
                        .set_processes_sharing_node_id(u64::try_from(reported).unwrap_or(u64::MAX));
                    if reported > 0 {
                        tracing::warn!(
                            node = %registration.node,
                            others = reported,
                            "other siphon-pbx processes have been running under this node id for longer than an upgrade takes to drain; two nodes need distinct SIPHON_PBX_NODE_ID values"
                        );
                    }
                }
                Err(error) => tracing::error!(
                    node = %registration.node,
                    %error,
                    "could not check whether another process shares this node id"
                ),
            }
        }
    })
}
