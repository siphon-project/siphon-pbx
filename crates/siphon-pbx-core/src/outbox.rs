//! What every outbox worker shares: the backoff between attempts and the wake that makes a queued row go now
//! rather than at the next poll.
//!
//! The outboxes themselves are tables of their own ([`crate::voicemail_email`], [`crate::recording_upload`]),
//! because what a row holds and what settling it means differ; these two small things do not.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;

/// How long to wait after the `attempts`th attempt failed: `first_retry`, doubling with every attempt after
/// the first, up to `longest_wait`.
pub fn backoff(first_retry: Duration, longest_wait: Duration, attempts: i32) -> Duration {
    let doublings = u32::try_from(attempts.saturating_sub(1).clamp(0, 30)).unwrap_or(0);
    first_retry
        .saturating_mul(2u32.saturating_pow(doublings))
        .min(longest_wait)
}

/// Wakes a worker when a row has been queued, so it is sent now rather than at the next poll. Waking is only
/// about promptness: a row queued with nobody to wake is still sent at the next poll.
#[derive(Debug, Clone, Default)]
pub struct Wake(Arc<Notify>);

impl Wake {
    /// Say a row was queued.
    pub fn wake(&self) {
        self.0.notify_one();
    }

    /// Resolves when [`Wake::wake`] has been called.
    pub async fn woken(&self) {
        self.0.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_from_the_first_retry_and_stops_at_the_longest() {
        let (first, longest) = (Duration::from_secs(60), Duration::from_secs(3600));
        let waits: Vec<u64> = (1..=8)
            .map(|attempts| backoff(first, longest, attempts).as_secs())
            .collect();
        assert_eq!(waits, [60, 120, 240, 480, 960, 1920, 3600, 3600]);
        // A positive control for the ceiling: the same first retry with a higher ceiling does not stop.
        assert_eq!(backoff(first, Duration::from_secs(7200), 7).as_secs(), 3840);
    }
}
