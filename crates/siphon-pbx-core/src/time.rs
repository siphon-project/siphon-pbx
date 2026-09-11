//! Moving instants between Postgres (`timestamptz`, read as [`SystemTime`]) and the rest of the
//! code, which uses [`jiff::Timestamp`].

use std::time::SystemTime;

use crate::error::{Error, Result};

/// A `timestamptz` read from Postgres, as a [`jiff::Timestamp`].
pub fn timestamp(value: SystemTime) -> Result<jiff::Timestamp> {
    jiff::Timestamp::try_from(value).map_err(|error| Error::Corrupt {
        what: "timestamp",
        reason: error.to_string(),
    })
}

/// A [`jiff::Timestamp`] to write to a `timestamptz` column.
pub fn system_time(value: jiff::Timestamp) -> SystemTime {
    SystemTime::from(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_survive_the_round_trip_to_millisecond_precision() {
        let instant: jiff::Timestamp = "2026-09-16T15:28:04.801Z".parse().expect("timestamp");
        assert_eq!(timestamp(system_time(instant)).expect("back"), instant);
    }
}
