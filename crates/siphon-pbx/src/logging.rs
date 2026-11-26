//! The subscriber siphon-pbx logs through, in the format `SIPHON_PBX_LOG_FORMAT` names.
//!
//! `pretty` is the formatting layer every release installed. `json` replaces it with one object per line
//! and no ANSI codes, carrying the timestamp, level, target, the event's fields (the message among them)
//! and the spans it was recorded under, which is what a log shipper parses. The console's log ring is a
//! separate layer installed beside either and sees exactly the same events, so the format changes how the
//! container's stdout reads and nothing else.

use std::sync::Arc;

use siphon_pbx_core::logging::LogFormat;
use siphon_pbx_core::system::logs::LogRing;
use tracing::Subscriber;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;

use crate::log_ring::LogRingLayer;

/// The subscriber for `format`, writing to `writer`, admitting what `filter` admits and filling `ring`.
pub fn subscriber<W>(
    format: LogFormat,
    filter: EnvFilter,
    ring: Arc<LogRing>,
    writer: W,
) -> impl Subscriber + Send + Sync + 'static
where
    W: for<'writer> MakeWriter<'writer> + Clone + Send + Sync + 'static,
{
    let pretty = (format == LogFormat::Pretty)
        .then(|| tracing_subscriber::fmt::layer().with_writer(writer.clone()));
    let json = (format == LogFormat::Json).then(|| {
        tracing_subscriber::fmt::layer()
            .json()
            .with_ansi(false)
            .with_current_span(true)
            .with_span_list(true)
            .with_writer(writer)
    });
    tracing_subscriber::registry()
        .with(filter)
        .with(pretty)
        .with(json)
        .with(LogRingLayer::new(ring))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::sync::Mutex;

    /// A writer that keeps what the subscriber wrote, so the test reads the bytes a container would log.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| io::Error::other("poisoned"))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn text(&self) -> String {
            let bytes = self.0.lock().map(|bytes| bytes.clone()).unwrap_or_default();
            String::from_utf8(bytes).unwrap_or_default()
        }
    }

    impl<'writer> MakeWriter<'writer> for Captured {
        type Writer = Captured;

        fn make_writer(&'writer self) -> Self::Writer {
            self.clone()
        }
    }

    /// Emit the same events through the subscriber for `format`; returns what it wrote and the ring.
    fn logged(format: LogFormat) -> (String, Arc<LogRing>) {
        let captured = Captured::default();
        let ring = Arc::new(LogRing::default());
        let subscriber = subscriber(
            format,
            EnvFilter::new("info"),
            Arc::clone(&ring),
            captured.clone(),
        );
        tracing::subscriber::with_default(subscriber, || {
            let span = tracing::info_span!("call", call_id = "b2b-1");
            let _entered = span.enter();
            tracing::info!(code = 480, "the dial failed");
            tracing::warn!("a second line");
            tracing::debug!("below the filter, so in neither the stdout nor the ring");
        });
        (captured.text(), ring)
    }

    #[test]
    fn json_is_one_object_per_line_with_level_target_fields_span_and_timestamp_and_no_ansi() {
        let (text, _ring) = logged(LogFormat::Json);
        assert!(!text.contains('\u{1b}'), "an ANSI escape in:\n{text}");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        let first: serde_json::Value = serde_json::from_str(lines[0]).expect("line 1 is JSON");
        assert_eq!(first["level"], "INFO");
        assert!(
            first["target"]
                .as_str()
                .is_some_and(|target| target.starts_with("siphon_pbx")),
            "{first}"
        );
        assert_eq!(first["fields"]["message"], "the dial failed");
        assert_eq!(first["fields"]["code"], 480);
        assert_eq!(first["span"]["name"], "call");
        assert_eq!(first["span"]["call_id"], "b2b-1");
        assert_eq!(first["spans"][0]["name"], "call");
        assert!(
            first["timestamp"]
                .as_str()
                .is_some_and(|stamp| stamp.len() > 10),
            "{first}"
        );
        let second: serde_json::Value = serde_json::from_str(lines[1]).expect("line 2 is JSON");
        assert_eq!(second["level"], "WARN");
    }

    #[test]
    fn pretty_is_not_json_so_the_json_assertions_above_can_fail() {
        // The positive control: the same events in the default format must not parse as JSON, or the test
        // above would pass for a subscriber that ignored the format.
        let (text, _ring) = logged(LogFormat::Pretty);
        assert!(text.contains("the dial failed"), "{text}");
        for line in text.lines() {
            assert!(
                serde_json::from_str::<serde_json::Value>(line).is_err(),
                "a pretty line parsed as JSON: {line}"
            );
        }
    }

    #[test]
    fn the_console_ring_holds_the_same_records_in_either_format() {
        let (_text, pretty_ring) = logged(LogFormat::Pretty);
        let (_text, json_ring) = logged(LogFormat::Json);
        let summary = |ring: &Arc<LogRing>| -> Vec<(String, String)> {
            ring.recent(None)
                .records
                .iter()
                .map(|record| (record.level.clone(), record.message.clone()))
                .collect()
        };
        assert_eq!(
            summary(&pretty_ring),
            vec![
                ("INFO".to_owned(), "the dial failed".to_owned()),
                ("WARN".to_owned(), "a second line".to_owned())
            ]
        );
        assert_eq!(summary(&json_ring), summary(&pretty_ring));
    }
}
