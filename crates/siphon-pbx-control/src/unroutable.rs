//! How often a call nothing can route is warned about.
//!
//! One warning per unroutable call is fine for a wrong number and useless under a sweep: a SIP port
//! reachable from the internet is swept at several INVITEs a second, and a line each would bury every
//! other thing the log is for while costing more than the response we stopped sending. So a source is
//! warned about at most once a window, and the warning past the window carries the count that went
//! unwarned, which is the number an operator actually wants — the rate, not each probe.
//!
//! The same shape siphon-sip 1.11.0 gave its own per-source parse-error warning. Nothing is lost by
//! staying quiet: every unroutable call is counted on
//! `siphon_pbx_calls_ended_total{outcome="dropped"}` or `{outcome="unknown_number"}` whether it is
//! warned about or not, and its INVITE is in the operator's capture either way.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;

use jiff::{SignedDuration, Timestamp};

use crate::incoming::CallSource;

/// How long a source stays quiet after it has been warned about.
const QUIET_FOR: SignedDuration = SignedDuration::from_secs(60);

/// The most sources tracked at once. Past it a source is warned about rather than the table growing:
/// the table is fed by whoever is calling us, so it is exactly the thing that must not grow without
/// bound.
const MOST_SOURCES: usize = 4096;

/// What one source has done since it was last warned about.
#[derive(Debug)]
struct Window {
    opened: Timestamp,
    unwarned: u64,
}

/// Which sources have been warned about lately.
#[derive(Debug, Default)]
pub struct UnroutableCalls {
    sources: Mutex<HashMap<String, Window>>,
}

impl UnroutableCalls {
    /// Whether `source` may be warned about at `now` and, when it may, how many of its calls went
    /// unwarned since the last warning. `None` means stay quiet.
    ///
    /// The first call from a source is always warned about, so a single wrong number still reads the
    /// way it always did, with `unwarned` zero.
    pub fn due(&self, source: &str, now: Timestamp) -> Option<u64> {
        let Ok(mut sources) = self.sources.lock() else {
            // A poisoned lock means a panic while the map was held, and the map is only ever held over
            // these few lines. Warn rather than go quiet on it.
            return Some(0);
        };
        if let Some(window) = sources.get_mut(source) {
            if now.duration_since(window.opened) < QUIET_FOR {
                window.unwarned = window.unwarned.saturating_add(1);
                return None;
            }
            let unwarned = window.unwarned;
            window.opened = now;
            window.unwarned = 0;
            return Some(unwarned);
        }
        if sources.len() >= MOST_SOURCES {
            // Forget the sources that have gone quiet. One of them calling again is due a warning of
            // its own, which is what forgetting it means, so nothing is swallowed by this.
            sources.retain(|_, window| now.duration_since(window.opened) < QUIET_FOR);
            if sources.len() >= MOST_SOURCES {
                return Some(0);
            }
        }
        sources.insert(
            source.to_owned(),
            Window {
                opened: now,
                unwarned: 0,
            },
        );
        Some(0)
    }
}

/// What a source is tracked by: its address, which a sweep cannot vary without moving, rather than the
/// binding — whose port a stream transport hands out anew per connection, which would make every probe
/// a fresh entry and the limit no limit at all.
pub fn tracked_as(source: CallSource<'_>) -> Cow<'_, str> {
    match (source.address, source.binding) {
        (Some(address), _) => Cow::Owned(address.to_string()),
        (None, Some(binding)) => Cow::Borrowed(binding),
        (None, None) => Cow::Borrowed("an unnamed source"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).expect("timestamp")
    }

    #[test]
    fn the_first_call_from_a_source_is_warned_about_with_nothing_unwarned() {
        let unroutable = UnroutableCalls::default();
        assert_eq!(unroutable.due("192.0.2.10", at(0)), Some(0));
    }

    #[test]
    fn a_source_stays_quiet_for_the_window_and_the_next_warning_carries_what_it_hid() {
        let unroutable = UnroutableCalls::default();
        assert_eq!(unroutable.due("192.0.2.10", at(0)), Some(0));
        for second in 1..=59 {
            assert_eq!(
                unroutable.due("192.0.2.10", at(second)),
                None,
                "second {second}"
            );
        }
        assert_eq!(unroutable.due("192.0.2.10", at(60)), Some(59));
        // The window reopens, so what it hid is not counted twice.
        assert_eq!(unroutable.due("192.0.2.10", at(61)), None);
        assert_eq!(unroutable.due("192.0.2.10", at(120)), Some(1));
    }

    #[test]
    fn one_source_going_quiet_does_not_quieten_another() {
        let unroutable = UnroutableCalls::default();
        assert_eq!(unroutable.due("192.0.2.10", at(0)), Some(0));
        assert_eq!(unroutable.due("192.0.2.10", at(1)), None);
        assert_eq!(unroutable.due("198.51.100.7", at(1)), Some(0));
    }

    #[test]
    fn the_table_does_not_grow_past_its_cap_and_a_source_past_it_is_still_warned_about() {
        let unroutable = UnroutableCalls::default();
        for index in 0..MOST_SOURCES {
            assert_eq!(unroutable.due(&format!("source-{index}"), at(0)), Some(0));
        }
        // Every tracked source is still inside its window, so nothing can be forgotten to make room —
        // and the one past the cap is warned about rather than recorded.
        assert_eq!(unroutable.due("192.0.2.10", at(1)), Some(0));
        assert_eq!(unroutable.sources.lock().expect("lock").len(), MOST_SOURCES);
    }

    #[test]
    fn a_source_that_has_gone_quiet_is_forgotten_to_make_room() {
        let unroutable = UnroutableCalls::default();
        for index in 0..MOST_SOURCES {
            assert_eq!(unroutable.due(&format!("source-{index}"), at(0)), Some(0));
        }
        // A window later every one of them has gone quiet, so the new source is recorded rather than
        // just warned about — and is then itself subject to the limit.
        assert_eq!(unroutable.due("192.0.2.10", at(60)), Some(0));
        assert_eq!(unroutable.due("192.0.2.10", at(61)), None);
        assert!(unroutable.sources.lock().expect("lock").len() <= MOST_SOURCES);
    }

    #[test]
    fn a_source_is_tracked_by_its_address_not_the_port_a_connection_was_given() {
        let first = CallSource {
            binding: Some("sip:192.0.2.10:41001;transport=tcp"),
            address: Some("192.0.2.10".parse().expect("address")),
            authenticated: None,
        };
        let second = CallSource {
            binding: Some("sip:192.0.2.10:41002;transport=tcp"),
            address: Some("192.0.2.10".parse().expect("address")),
            authenticated: None,
        };
        assert_eq!(tracked_as(first), tracked_as(second));
        assert_eq!(tracked_as(first), "192.0.2.10");
    }

    #[test]
    fn a_source_with_no_address_falls_back_to_its_binding_and_then_to_a_name() {
        assert_eq!(
            tracked_as(CallSource {
                binding: Some("sip:192.0.2.10:5060;transport=udp"),
                address: None,
                authenticated: None,
            }),
            "sip:192.0.2.10:5060;transport=udp"
        );
        assert_eq!(tracked_as(CallSource::default()), "an unnamed source");
    }
}
