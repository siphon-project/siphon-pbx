//! The `tracing` layer that fills siphon-pbx's own log ring.
//!
//! It lives here, beside where the subscriber is built, so the core crate holds the ring
//! ([`siphon_pbx_core::system::logs`]) without needing a subscriber dependency of its own. It is installed
//! **beside** the formatting layer, never instead of it: the container log is unchanged and this is an
//! addition, so nothing that reads `docker logs` today stops working.
//!
//! One property is worth naming because it is easy to get backwards: the layer sees only what the
//! `EnvFilter` above it already admits. `RUST_LOG=warn` therefore leaves the console's log view with
//! warnings only, the same shape siphon-sip's ring has, and no amount of asking for `info` in the console
//! can recover a record the filter never let through.

use std::sync::Arc;

use siphon_pbx_core::system::logs::{Incoming, LogRing, MAX_FIELDS};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

/// A `tracing` layer that puts every event it is given into a [`LogRing`].
pub struct LogRingLayer {
    ring: Arc<LogRing>,
}

impl LogRingLayer {
    /// A layer filling `ring`.
    pub fn new(ring: Arc<LogRing>) -> Self {
        Self { ring }
    }
}

impl<S: Subscriber> Layer<S> for LogRingLayer {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut collector = Collector::default();
        event.record(&mut collector);
        let metadata = event.metadata();
        // Every string is bounded by `LogRing::push`, not here, so nothing can put an unbounded record in
        // by going round this layer.
        self.ring.push(Incoming {
            timestamp_ms: now_ms(),
            level: metadata.level().as_str().to_owned(),
            target: metadata.target().to_owned(),
            message: collector.message,
            call_id: collector.call_id,
            fields: collector.fields,
        });
    }
}

/// Milliseconds since the epoch.
///
/// A log record's own timestamp is not flow logic, so the injected-clock rule does not reach it — and
/// there is no clock to inject into a `tracing` layer, which is called from anywhere.
fn now_ms() -> u64 {
    u64::try_from(jiff::Timestamp::now().as_millisecond()).unwrap_or(0)
}

/// Pulls the message, the call id and the remaining fields out of one event.
#[derive(Default)]
struct Collector {
    message: String,
    call_id: Option<String>,
    fields: Vec<(String, String)>,
}

impl Collector {
    fn add(&mut self, field: &Field, value: String) {
        match field.name() {
            // `tracing`'s own name for the event's text.
            "message" => self.message = value,
            // Lifted out because it is what an operator correlates a log line to a call by, and it is the
            // field every call-path event in this codebase carries.
            "call_id" => self.call_id = Some(value),
            name => {
                // Stops collecting rather than collecting and discarding, so a call site with a great
                // many fields costs nothing here either.
                if self.fields.len() < MAX_FIELDS {
                    self.fields.push((name.to_owned(), value));
                }
            }
        }
    }
}

impl Visit for Collector {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.add(field, format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.add(field, value.to_owned());
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.add(field, value.to_string());
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.add(field, value.to_string());
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.add(field, value.to_string());
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.add(field, value.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    /// Emit events into a ring through a real subscriber, so what is asserted is what this layer makes of
    /// a genuine `tracing` event rather than a record built by hand.
    fn through_tracing(events: impl FnOnce()) -> Arc<LogRing> {
        let ring = Arc::new(LogRing::default());
        let subscriber = tracing_subscriber::registry().with(LogRingLayer::new(Arc::clone(&ring)));
        tracing::subscriber::with_default(subscriber, events);
        ring
    }

    #[test]
    fn an_event_becomes_a_record_with_its_level_target_message_and_fields() {
        let ring = through_tracing(|| {
            tracing::warn!(call_id = "b2b-1", code = 603, "the dial failed");
        });
        let recent = ring.recent(None);
        assert_eq!(recent.records.len(), 1);
        let record = &recent.records[0];
        assert_eq!(record.level, "WARN");
        assert_eq!(record.message, "the dial failed");
        // Lifted out of the fields, because it is what a reader correlates by.
        assert_eq!(record.call_id.as_deref(), Some("b2b-1"));
        assert_eq!(record.fields, vec![("code".to_owned(), "603".to_owned())]);
        assert!(record.target.starts_with("siphon_pbx"), "{}", record.target);
        assert!(
            record.timestamp_ms > 1_700_000_000_000,
            "{}",
            record.timestamp_ms
        );
    }

    #[test]
    fn every_level_reaches_the_ring_and_is_spelled_the_way_siphon_sip_spells_it() {
        let ring = through_tracing(|| {
            tracing::error!("one");
            tracing::warn!("two");
            tracing::info!("three");
            tracing::debug!("four");
            tracing::trace!("five");
        });
        let levels: Vec<String> = ring
            .recent(None)
            .records
            .iter()
            .map(|record| record.level.clone())
            .collect();
        // Upper-case, which is what makes one list component render siphon-sip's records and these.
        assert_eq!(levels, vec!["ERROR", "WARN", "INFO", "DEBUG", "TRACE"]);
    }

    #[test]
    fn a_field_of_every_kind_is_rendered_rather_than_dropped() {
        #[derive(Debug)]
        struct Shape {
            #[allow(
                dead_code,
                reason = "read only through Debug, which is the point of the test"
            )]
            legs: u8,
        }
        let ring = through_tracing(|| {
            tracing::info!(
                text = "a string",
                signed = -7_i64,
                unsigned = 7_u64,
                flag = true,
                shape = ?Shape { legs: 3 },
                "every kind"
            );
        });
        let record = ring.recent(None).records.remove(0);
        let fields: std::collections::BTreeMap<String, String> =
            record.fields.into_iter().collect();
        assert_eq!(fields.get("text").map(String::as_str), Some("a string"));
        assert_eq!(fields.get("signed").map(String::as_str), Some("-7"));
        assert_eq!(fields.get("unsigned").map(String::as_str), Some("7"));
        assert_eq!(fields.get("flag").map(String::as_str), Some("true"));
        assert_eq!(
            fields.get("shape").map(String::as_str),
            Some("Shape { legs: 3 }")
        );
    }

    #[test]
    fn an_error_field_is_rendered_by_its_display_and_not_its_debug() {
        // `%error` is how this codebase logs a failure, so what reaches an operator has to be the
        // message rather than the enum's shape.
        let ring = through_tracing(|| {
            let error: Box<dyn std::error::Error> =
                Box::new(std::io::Error::other("the volume is read-only"));
            tracing::error!(error = error.as_ref(), "could not write");
        });
        let record = ring.recent(None).records.remove(0);
        assert_eq!(record.message, "could not write");
        assert_eq!(
            record.fields,
            vec![("error".to_owned(), "the volume is read-only".to_owned())]
        );
    }

    #[test]
    fn an_event_with_a_great_many_fields_stops_being_collected_rather_than_growing() {
        let ring = through_tracing(|| {
            tracing::info!(
                a = 1,
                b = 2,
                c = 3,
                d = 4,
                e = 5,
                f = 6,
                g = 7,
                h = 8,
                i = 9,
                j = 10,
                k = 11,
                l = 12,
                m = 13,
                n = 14,
                o = 15,
                p = 16,
                q = 17,
                r = 18,
                s = 19,
                t = 20,
                u = 21,
                v = 22,
                w = 23,
                x = 24,
                y = 25,
                z = 26,
                a1 = 27,
                b1 = 28,
                c1 = 29,
                d1 = 30,
                e1 = 31,
                f1 = 32,
                g1 = 33,
                h1 = 34,
                i1 = 35,
                "many fields"
            );
        });
        let record = ring.recent(None).records.remove(0);
        assert_eq!(record.fields.len(), MAX_FIELDS);
        // The positive control: the message and the earliest fields survive, so the cap dropped the tail
        // rather than the whole record.
        assert_eq!(record.message, "many fields");
        assert_eq!(record.fields[0], ("a".to_owned(), "1".to_owned()));
    }
}
