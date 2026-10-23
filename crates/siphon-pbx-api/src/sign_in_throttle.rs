//! How many wrong passwords one address may send to the password sign-in routes, the console's and every
//! organisation's together: a fixed number in each window of time, counted on this instance.
//!
//! **Failures are what is counted, not attempts.** An office behind one NAT address signs dozens of
//! people in each morning, and counting their successes would refuse the next colleague for somebody
//! else's correct password. Guessing is what the throttle is for, and guessing is wrong passwords. Every
//! attempt is still counted *when it begins* and handed back once the password proves right (see
//! [`Admitted`]), so several guesses sent at once cannot all slip past a limit none of them has reached
//! yet: the count is taken before the database is asked, not after it answers.
//!
//! Once an address has spent its failures, everything it sends is refused until its window ends, a right
//! password included. Refusing only the wrong ones would tell a guesser which guess was right, which is no
//! throttle at all. The refusal names the address's own count, so it never touches another address: an
//! organisation's users are not locked out because somebody elsewhere is guessing.
//!
//! An IPv6 client is counted by its /64, which is the least a single subscriber is given: counting each
//! address would hand one guesser 2^64 separate budgets.
//!
//! The table is bounded by [`TRACKED_ADDRESSES`]. Windows that have ended are dropped on every attempt,
//! and when the table is still full the oldest window gives way to the new one; an attacker with that
//! many addresses is not slowed by a per-address count anyway, and a full table must not refuse anybody.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::{ApiError, AppState, ClientAddress};

/// How many wrong passwords one address may send in a window.
pub const SIGN_IN_FAILURES: u32 = 10;

/// How long a window lasts.
pub const SIGN_IN_WINDOW: Duration = Duration::from_secs(5 * 60);

/// The most addresses counted at once. A window is a few dozen bytes, so this is well under a megabyte.
pub const TRACKED_ADDRESSES: usize = 10_000;

/// One address's window: when it began and how many attempts it holds.
#[derive(Debug, Clone, Copy)]
struct Window {
    started: Instant,
    count: u32,
}

/// The failed sign-ins each address has sent in its current window.
#[derive(Debug)]
pub struct SignInThrottle {
    limit: u32,
    window: Duration,
    capacity: usize,
    windows: Mutex<HashMap<IpAddr, Window>>,
}

impl Default for SignInThrottle {
    fn default() -> Self {
        Self::new(SIGN_IN_FAILURES, SIGN_IN_WINDOW, TRACKED_ADDRESSES)
    }
}

/// An attempt that has been counted against its address. Hand it back with
/// [`SignInThrottle::hand_back`] when the password was right, or was never checked; dropped, it stays
/// counted as a failure.
#[derive(Debug)]
#[must_use = "a right password must hand the attempt back, or it is counted as a wrong one"]
pub struct Admitted {
    key: IpAddr,
    started: Instant,
}

impl SignInThrottle {
    /// `limit` failures per address in every `window`, counting at most `capacity` addresses.
    pub fn new(limit: u32, window: Duration, capacity: usize) -> Self {
        Self {
            limit,
            window,
            capacity: capacity.max(1),
            windows: Mutex::new(HashMap::new()),
        }
    }

    /// Count an attempt from `address` at `now`. Refused once the address's window holds the limit, with
    /// how long until the window ends.
    pub fn admit(&self, address: IpAddr, now: Instant) -> Result<Admitted, Duration> {
        let key = counted_as(address);
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        let ended = |window: &Window| now.saturating_duration_since(window.started) >= self.window;
        // Every pass drops the windows that have ended, so the table holds only addresses that failed
        // within the last window. A sign-in is rare enough that walking it each time costs nothing.
        windows.retain(|_, window| !ended(window));
        if !windows.contains_key(&key) && windows.len() >= self.capacity {
            let oldest = windows
                .iter()
                .min_by_key(|(_, window)| window.started)
                .map(|(oldest, _)| *oldest);
            if let Some(oldest) = oldest {
                windows.remove(&oldest);
            }
        }
        let window = windows.entry(key).or_insert(Window {
            started: now,
            count: 0,
        });
        if window.count >= self.limit {
            let elapsed = now.saturating_duration_since(window.started);
            return Err(self.window.saturating_sub(elapsed));
        }
        window.count = window.count.saturating_add(1);
        Ok(Admitted {
            key,
            started: window.started,
        })
    }

    /// The attempt was not a wrong password — it was right, or the database could not be asked — so it is
    /// no failure and no longer counts. An attempt from a window that has since ended or given way is not
    /// handed back to the window that replaced it.
    pub fn hand_back(&self, attempt: Admitted) {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(window) = windows.get_mut(&attempt.key)
            && window.started == attempt.started
        {
            window.count = window.count.saturating_sub(1);
            if window.count == 0 {
                windows.remove(&attempt.key);
            }
        }
    }

    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Count a password sign-in from `client` before its password is checked, or refuse it with `429` and
/// count it as a failed sign-in. `site` says which sign-in it was, for the log.
pub(crate) fn admit(
    state: &AppState,
    ClientAddress(client): ClientAddress,
    site: &'static str,
) -> Result<Admitted, ApiError> {
    state
        .sign_in_throttle
        .admit(client, Instant::now())
        .map_err(|retry_after| {
            state.metrics.sign_in(false);
            tracing::info!(
                %client,
                site,
                retry_after_secs = retry_after.as_secs(),
                "refused a password sign-in: this address has sent too many wrong passwords"
            );
            ApiError::too_many_sign_ins(retry_after)
        })
}

/// What an address is counted as: itself for IPv4, its /64 for IPv6.
fn counted_as(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V4(address) => IpAddr::V4(address),
        IpAddr::V6(address) => {
            IpAddr::V6(Ipv6Addr::from(u128::from(address) & !u128::from(u64::MAX)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn address(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    /// One failed attempt: counted and never handed back.
    fn fail(throttle: &SignInThrottle, from: &str, now: Instant) -> Result<(), Duration> {
        throttle.admit(address(from), now).map(drop)
    }

    #[test]
    fn an_address_is_refused_past_its_failures_until_its_window_ends() {
        let throttle = SignInThrottle::new(3, MINUTE, 100);
        let start = Instant::now();
        for second in 0..3 {
            assert_eq!(
                fail(&throttle, "192.0.2.1", start + Duration::from_secs(second)),
                Ok(())
            );
        }
        assert_eq!(
            fail(&throttle, "192.0.2.1", start + Duration::from_secs(20)),
            Err(Duration::from_secs(40)),
            "refused with the rest of the window"
        );
        assert_eq!(fail(&throttle, "192.0.2.1", start + MINUTE), Ok(()));
    }

    #[test]
    fn another_address_is_served_while_one_is_refused() {
        let throttle = SignInThrottle::new(1, MINUTE, 100);
        let start = Instant::now();
        assert_eq!(fail(&throttle, "192.0.2.1", start), Ok(()));
        assert!(fail(&throttle, "192.0.2.1", start).is_err());
        assert_eq!(fail(&throttle, "192.0.2.2", start), Ok(()));
    }

    #[test]
    fn a_right_password_is_handed_back_and_costs_nothing() {
        let throttle = SignInThrottle::new(2, MINUTE, 100);
        let start = Instant::now();
        for _ in 0..50 {
            let attempt = throttle
                .admit(address("192.0.2.1"), start)
                .expect("admitted");
            throttle.hand_back(attempt);
        }
        assert_eq!(throttle.tracked(), 0, "nothing is left of right passwords");
        // The positive control: the same number of wrong ones is refused.
        assert_eq!(fail(&throttle, "192.0.2.1", start), Ok(()));
        assert_eq!(fail(&throttle, "192.0.2.1", start), Ok(()));
        assert!(fail(&throttle, "192.0.2.1", start).is_err());
    }

    #[test]
    fn attempts_in_flight_together_cannot_pass_a_limit_none_has_reached() {
        let throttle = SignInThrottle::new(2, MINUTE, 100);
        let start = Instant::now();
        // Three sent at once, none answered yet: the third is refused before the database is asked.
        let first = throttle.admit(address("192.0.2.1"), start);
        let second = throttle.admit(address("192.0.2.1"), start);
        let third = throttle.admit(address("192.0.2.1"), start);
        assert!(first.is_ok() && second.is_ok());
        assert!(third.is_err());
    }

    #[test]
    fn an_ipv6_client_is_counted_by_its_slash_64() {
        let throttle = SignInThrottle::new(1, MINUTE, 100);
        let start = Instant::now();
        assert_eq!(fail(&throttle, "2001:db8:1:2::1", start), Ok(()));
        assert!(
            fail(&throttle, "2001:db8:1:2:ffff::9", start).is_err(),
            "another address in the same /64"
        );
        assert_eq!(fail(&throttle, "2001:db8:1:3::1", start), Ok(()));
    }

    #[test]
    fn the_table_never_holds_more_than_its_capacity() {
        let throttle = SignInThrottle::new(5, MINUTE, 64);
        let start = Instant::now();
        for host in 0..1000u16 {
            // A /64 each, in the documentation range, so each is an address of its own to the table.
            let from = address(&format!("2001:db8:0:{host:x}::1"));
            let now = start + Duration::from_millis(u64::from(host));
            assert!(
                throttle.admit(from, now).is_ok(),
                "a full table refuses nobody"
            );
            assert!(throttle.tracked() <= 64);
        }
        assert_eq!(throttle.tracked(), 64);
    }

    #[test]
    fn the_table_drains_to_nothing_once_every_window_has_ended() {
        let throttle = SignInThrottle::new(5, MINUTE, TRACKED_ADDRESSES);
        let start = Instant::now();
        for host in 0..16u8 {
            assert_eq!(fail(&throttle, &format!("192.0.2.{host}"), start), Ok(()));
        }
        assert_eq!(throttle.tracked(), 16);
        // One more address after every window has ended, with the table far from full: the ended ones are
        // gone all the same.
        assert_eq!(fail(&throttle, "203.0.113.1", start + MINUTE), Ok(()));
        assert_eq!(throttle.tracked(), 1, "the ended windows drained away");
        // And right passwords leave nothing behind at all.
        let attempt = throttle
            .admit(address("203.0.113.2"), start + MINUTE)
            .expect("admitted");
        throttle.hand_back(attempt);
        assert_eq!(throttle.tracked(), 1);
    }
}
