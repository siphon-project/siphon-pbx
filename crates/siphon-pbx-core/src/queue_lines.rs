//! How long a queue's line is and how long its oldest caller has waited, as one node's engine knows it.
//!
//! Each node runs its own queue engine for an organisation's queue (until one node owns a queue), so a
//! single engine knows only the callers that joined through its own node. The live host in the control crate
//! answers for its engine through [`QueueLines`]; the HTTP API, which cannot reach the control crate, reads
//! it through the same trait and adds the other nodes' answers to it ([`QueueLine::combined`]).
//!
//! **Counts and durations only.** Nothing here names a caller.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::QueueId;

use crate::TenantId;

/// One node's line for one queue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueLine {
    /// Callers waiting in the line, however far they are from the front.
    pub waiting: u32,
    /// How long the caller who has waited longest has waited, in whole seconds. Zero for an empty line.
    pub longest_wait_secs: u64,
}

impl QueueLine {
    /// This line and `other`, as one: the callers add up and the longest wait is the longer of the two.
    #[must_use]
    pub fn combined(self, other: Self) -> Self {
        Self {
            waiting: self.waiting.saturating_add(other.waiting),
            longest_wait_secs: self.longest_wait_secs.max(other.longest_wait_secs),
        }
    }
}

/// An answer, once it arrives.
pub type LineFuture<'a> = Pin<Box<dyn Future<Output = QueueLine> + Send + 'a>>;

/// Answers for the queues this node runs.
pub trait QueueLines: Send + Sync + 'static {
    /// `queue`'s line on this node, for `tenant`. A queue this node is not running has an empty line.
    fn line<'a>(&'a self, tenant: &'a TenantId, queue: &'a QueueId) -> LineFuture<'a>;
}

/// Where the process's [`QueueLines`] is put once it exists, because the HTTP API's state is built before
/// the queue host it reads. Until one is set every line is empty, which is what a node running no queue
/// would say.
#[derive(Default)]
pub struct QueueLinesSlot {
    inner: OnceLock<Arc<dyn QueueLines>>,
}

impl QueueLinesSlot {
    /// Set the answerer. The first one stays.
    pub fn set(&self, lines: Arc<dyn QueueLines>) {
        let _ = self.inner.set(lines);
    }
}

impl QueueLines for QueueLinesSlot {
    fn line<'a>(&'a self, tenant: &'a TenantId, queue: &'a QueueId) -> LineFuture<'a> {
        match self.inner.get() {
            Some(lines) => lines.line(tenant, queue),
            None => Box::pin(async { QueueLine::default() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_add_up_and_the_longest_wait_is_the_longer_one() {
        let first = QueueLine {
            waiting: 2,
            longest_wait_secs: 30,
        };
        let second = QueueLine {
            waiting: 3,
            longest_wait_secs: 75,
        };
        assert_eq!(
            first.combined(second),
            QueueLine {
                waiting: 5,
                longest_wait_secs: 75
            }
        );
        // The control: an empty line adds nothing and shortens nothing.
        assert_eq!(first.combined(QueueLine::default()), first);
    }

    #[tokio::test]
    async fn an_unset_slot_says_every_line_is_empty_and_a_set_one_answers() {
        struct Fixed;
        impl QueueLines for Fixed {
            fn line<'a>(&'a self, _: &'a TenantId, _: &'a QueueId) -> LineFuture<'a> {
                Box::pin(async {
                    QueueLine {
                        waiting: 4,
                        longest_wait_secs: 9,
                    }
                })
            }
        }
        let tenant = TenantId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
        let queue = QueueId::from("sales");
        let slot = QueueLinesSlot::default();
        assert_eq!(slot.line(&tenant, &queue).await, QueueLine::default());
        slot.set(Arc::new(Fixed));
        assert_eq!(slot.line(&tenant, &queue).await.waiting, 4);
    }
}
