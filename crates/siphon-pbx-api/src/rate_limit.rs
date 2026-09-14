//! How many requests an API token may send to `/mcp`: a fixed number in each window of time, counted
//! per token on this instance. A program that loops on a tool call slows down there instead of taking
//! the database and the simulator with it.
//!
//! The count lives in memory, so each instance keeps its own: behind a proxy that spreads requests
//! over several instances, a token can send up to the limit to each of them.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use siphon_pbx_core::ApiTokenId;

/// How many requests a token may send in a minute, unless the server is built with another limit.
pub const TOKEN_REQUESTS_PER_MINUTE: u32 = 120;

/// One token's window: when it began and how many requests it has counted.
#[derive(Debug, Clone, Copy)]
struct Window {
    started: Instant,
    count: u32,
}

/// The requests each token has sent in its current window.
#[derive(Debug)]
pub struct TokenLimits {
    limit: u32,
    window: Duration,
    windows: Mutex<HashMap<ApiTokenId, Window>>,
}

impl TokenLimits {
    /// `limit` requests per token in every `window`.
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Count a request by `token` at `now`. Refused past the limit, with how long until the token's
    /// window ends. Windows that have ended are forgotten here, so the table holds only tokens that
    /// sent something within the last window.
    pub fn admit(&self, token: &ApiTokenId, now: Instant) -> Result<(), Duration> {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        windows.retain(|_, window| now.saturating_duration_since(window.started) < self.window);
        let window = windows.entry(token.clone()).or_insert(Window {
            started: now,
            count: 0,
        });
        if window.count >= self.limit {
            let elapsed = now.saturating_duration_since(window.started);
            return Err(self.window.saturating_sub(elapsed));
        }
        window.count = window.count.saturating_add(1);
        Ok(())
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn token(id: &str) -> ApiTokenId {
        ApiTokenId::new(id)
    }

    #[test]
    fn a_token_is_refused_past_its_limit_until_its_window_ends() {
        let limits = TokenLimits::new(3, MINUTE);
        let start = Instant::now();
        let busy = token("busy");
        for second in 0..3 {
            assert_eq!(
                limits.admit(&busy, start + Duration::from_secs(second)),
                Ok(())
            );
        }
        assert_eq!(
            limits.admit(&busy, start + Duration::from_secs(20)),
            Err(Duration::from_secs(40)),
            "refused with the rest of the window"
        );
        assert_eq!(
            limits.admit(&busy, start + Duration::from_secs(59)),
            Err(Duration::from_secs(1))
        );
        // A new window begins once the old one has ended.
        assert_eq!(limits.admit(&busy, start + MINUTE), Ok(()));
    }

    #[test]
    fn every_token_is_counted_on_its_own() {
        let limits = TokenLimits::new(1, MINUTE);
        let start = Instant::now();
        assert_eq!(limits.admit(&token("one"), start), Ok(()));
        assert!(limits.admit(&token("one"), start).is_err());
        assert_eq!(limits.admit(&token("two"), start), Ok(()));
    }

    #[test]
    fn the_table_holds_only_tokens_whose_window_has_not_ended() {
        let limits = TokenLimits::new(5, MINUTE);
        let start = Instant::now();
        for id in 0..100 {
            assert_eq!(limits.admit(&token(&format!("token-{id}")), start), Ok(()));
        }
        assert_eq!(limits.tracked(), 100);
        // One request after every window has ended leaves only its own token behind.
        assert_eq!(limits.admit(&token("later"), start + MINUTE), Ok(()));
        assert_eq!(limits.tracked(), 1, "the ended windows drain away");
    }
}
