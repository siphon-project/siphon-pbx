//! Keeping the web-call table honest: the calls a restarted node can no longer be carrying, the calls of a
//! node that stopped beating, and rows past their retention.
//!
//! A web call's token is `used` while its call is up, and that is what the organisation's concurrency limit
//! counts, so a call that ends without anyone releasing it would hold a slot for ever. The actor releases its
//! own token when it ends (`siphon_pbx_control::web_call::serve`); this module covers what the actor cannot:
//! a process that died with calls up.

use std::time::Duration;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::instances::{self, NodeId};
use siphon_pbx_core::{leader, web_calls};

/// How often the leader sweeps. Short, because a crashed node's calls hold their organisations' limits until
/// it runs.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// Release every call this node had up when it last ran: it has just started and none of them has an actor.
/// Run once at startup, before any call is taken. A failure is logged and does not stop startup: the leader's
/// sweep releases the same rows once this node stops beating, or at once if it never does.
pub async fn reconcile(database: &Database, node: &NodeId) {
    match web_calls::reconcile_node(database, node, jiff::Timestamp::now()).await {
        Ok(0) => {}
        Ok(released) => tracing::warn!(
            node = %node,
            released,
            "released the web calls this node was carrying when it last stopped"
        ),
        Err(error) => tracing::error!(
            node = %node,
            %error,
            "the web calls this node was carrying when it last stopped could not be released"
        ),
    }
}

/// Sweep as the leader, for ever: release the web calls of a node that stopped beating, delete rows past their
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
                                "released the web calls of a node that stopped beating"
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
