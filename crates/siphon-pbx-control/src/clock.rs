//! Where the adapter reads the time.
//!
//! The flow engine never reads a clock: the adapter passes the time in with every event. Keeping that
//! reading behind a trait lets the actor's tests run on a clock they control.

use jiff::Timestamp;

/// A source of the current time.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Timestamp;
}

/// The wall clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}
