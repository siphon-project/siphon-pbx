//! Telling siphon-sip to re-read what siphon-pbx serves it, the moment a trunk changes.
//!
//! siphon-sip polls siphon-pbx for the trunks it registers to and the carriers a call goes out through,
//! and reconciles what it holds against each answer ([`crate::siphon_sip`]). The poll alone is enough to
//! be correct, and on its own it is what an administrator waits out: they save a trunk and watch the
//! Trunks page say nothing for most of an interval. `POST /admin/registrants/refresh` and
//! `POST /admin/gateways/refresh` make the change live in about the time one request takes, which turns
//! that interval into a backstop for a refresh that did not arrive.
//!
//! # Why this is a nudge and not a call
//!
//! A trunk write must never wait on siphon-sip, and must never fail because of it. Saving a trunk is an
//! administrator pressing a button; siphon-sip being unreachable is not a reason to refuse the save, and
//! the poll makes the change land anyway. So the write raises a nudge — synchronous, infallible, and
//! incapable of blocking — and a task of its own does the asking. **The route cannot observe the
//! outcome, which is the point: there is no path by which a refused refresh becomes a refused save.**
//!
//! A nudge raised while a refresh is in flight is kept, not dropped, so a change saved in that window is
//! not the one that waits for the poll. Several raised before the task wakes collapse into one, which is
//! what should happen: the answer is the whole desired state, so one read covers every change in it.
//!
//! # A refused token is not retried here either
//!
//! [`super::sip_admin`] latches on a refused token and says so once, because siphon-sip scores
//! every refusal toward an auto-ban of this address. Nothing in this module retries on its own: one
//! nudge is one attempt, and the interval siphon-sip polls on is the only thing that tries again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::Notify;

use super::sip_admin::{RefreshReport, SipAdmin, SipAdminError};

/// A request, from whoever changed a trunk, that siphon-sip read the answer again now.
#[derive(Debug, Default)]
pub struct ProvisioningRefresh {
    wanted: Notify,
    /// How many nudges have been raised. Kept because the effect of a nudge is otherwise invisible from
    /// the outside: it is what lets a test say that saving a trunk asked for a refresh, and what tells an
    /// operator reading the logs whether the write path is nudging at all.
    raised: AtomicU64,
    /// How many refreshes have been attempted, whatever came back.
    attempted: AtomicU64,
}

impl ProvisioningRefresh {
    /// Ask for a refresh. Never blocks, never fails, and never waits for siphon-sip.
    pub fn refresh_soon(&self) {
        self.raised.fetch_add(1, Ordering::Relaxed);
        // A permit with nobody waiting is kept, so a nudge raised mid-refresh is not lost.
        self.wanted.notify_one();
    }

    /// How many nudges have been raised since this started.
    pub fn raised(&self) -> u64 {
        self.raised.load(Ordering::Relaxed)
    }

    /// How many refreshes have been attempted since this started.
    pub fn attempted(&self) -> u64 {
        self.attempted.load(Ordering::Relaxed)
    }

    /// Wait until somebody changed a trunk.
    async fn wait_for_a_nudge(&self) {
        self.wanted.notified().await;
    }
}

/// Ask siphon-sip to re-read both answers whenever a trunk changes, for as long as this runs.
///
/// Never returns. Nothing here is fatal: every outcome is logged and the next nudge is waited for, since
/// the poll is what guarantees the change lands and this only makes it sooner.
pub async fn keep_fresh(admin: Arc<SipAdmin>, refresh: Arc<ProvisioningRefresh>) {
    loop {
        refresh.wait_for_a_nudge().await;
        refresh.attempted.fetch_add(1, Ordering::Relaxed);
        refresh_once(&admin).await;
    }
}

/// One pass: both sources, each reported on its own.
///
/// Both are asked even if the first fails, because they are independent answers and a trunk write
/// changed both. Nothing is retried: see the module documentation.
pub async fn refresh_once(admin: &SipAdmin) {
    report(
        "the trunks to register to",
        admin.refresh_registrants().await,
    );
    report(
        "the carriers to call out through",
        admin.refresh_gateways().await,
    );
}

/// Say what a refresh did, at the level the outcome deserves.
///
/// The levels are the whole point of doing this by hand. A refused token is an `error!` because it is a
/// deployment fault that will not fix itself and it stops every refresh from now on. A source siphon-sip
/// could not read is a `warn!` because the estate is intact and the poll will try again. Anything
/// unreachable is a `debug!`: siphon-sip restarting while an administrator saves a trunk is ordinary, the
/// poll covers it, and an `error!` per save would train an operator to ignore the log.
fn report(what: &str, outcome: Result<RefreshReport, SipAdminError>) {
    match outcome {
        Ok(report) => {
            // At debug: a save that changed nothing siphon-sip did not already have is the common case
            // and says nothing worth a line. `rejected` is the exception and is raised on its own below.
            tracing::debug!(
                what,
                added = report.added,
                updated = report.updated,
                removed = report.removed,
                rejected = report.rejected,
                "siphon-sip re-read what siphon-pbx serves it"
            );
            if report.rejected > 0 {
                // siphon-sip would not take something siphon-pbx served it, and this counter is the only
                // place that is visible: its own reason is in siphon-sip's log, not in the answer.
                tracing::warn!(
                    what,
                    rejected = report.rejected,
                    "siphon-sip refused some of what siphon-pbx serves it; its own log says which and why"
                );
            }
        }
        Err(SipAdminError::Unauthorized) => {
            // Already said loudly and once by the client, which latches. Saying it again per save is
            // what the latch exists to prevent.
            tracing::debug!(
                what,
                "not asking siphon-sip to re-read anything: it refused siphon-pbx's admin token"
            );
        }
        Err(error @ SipAdminError::NothingToRefresh { .. }) => {
            tracing::error!(%error, what, "siphon-sip is not reading its trunks from siphon-pbx");
        }
        Err(error @ SipAdminError::SourceUnreadable { .. }) => {
            tracing::warn!(%error, what, "a trunk change will land on the next poll instead");
        }
        Err(error) => {
            tracing::debug!(
                %error,
                what,
                "siphon-sip could not be asked to re-read now; the change lands on its next poll"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nudge_is_counted_so_that_asking_for_one_is_visible_from_outside() {
        let refresh = ProvisioningRefresh::default();
        assert_eq!(refresh.raised(), 0);
        refresh.refresh_soon();
        refresh.refresh_soon();
        assert_eq!(refresh.raised(), 2);
        // Nothing has asked siphon-sip anything: raising a nudge is not sending a request, which is what
        // keeps a trunk write off siphon-sip's critical path.
        assert_eq!(refresh.attempted(), 0);
    }

    #[tokio::test]
    async fn a_nudge_raised_before_anyone_waits_is_kept_rather_than_missed() {
        let refresh = ProvisioningRefresh::default();
        refresh.refresh_soon();
        // Already raised, so this returns at once. Without the kept permit a trunk saved just before the
        // task reached its wait would sit until the poll, which is the bug this shape avoids.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            refresh.wait_for_a_nudge(),
        )
        .await
        .expect("a nudge raised before the wait is still delivered");
    }

    #[tokio::test]
    async fn several_nudges_collapse_into_one_pass() {
        let refresh = ProvisioningRefresh::default();
        for _ in 0..5 {
            refresh.refresh_soon();
        }
        refresh.wait_for_a_nudge().await;
        // One permit, not five: the answer is the whole desired state, so one read covers every change
        // that was saved. A second wait has nothing to take.
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                refresh.wait_for_a_nudge(),
            )
            .await
            .is_err(),
            "five nudges should not mean five reads"
        );
        assert_eq!(refresh.raised(), 5, "though all five are still counted");
    }
}
