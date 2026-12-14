//! siphon-pbx's own log, in a bounded ring inside the process.
//!
//! # Why this and not a file or a shared volume
//!
//! The obvious arrangement — one volume all three containers write their logs to — cannot be built.
//! Docker's `json-file` driver chooses the path itself, under a root-owned directory, and `log_opt` takes
//! `max-size`, `max-file`, `labels`, `env` and `compress` and **no path at all**. Making those files
//! readable means bind-mounting the daemon's own container directory, which exposes every container on the
//! host and needs root to read, while siphon-pbx runs as uid 10001. That is close enough to handing it the
//! docker socket to be the same decision, and the socket was already refused.
//!
//! So each component is read where it genuinely has a surface. siphon-sip has one, its admin log tail
//! ([`super::sip_admin`]). siphon-pbx is this process, so it needs no surface at all: the ring below keeps
//! the last [`CAPACITY`] records in memory, bounded by construction, with no file, no volume, no listener
//! and nothing to rotate. **siphon-rtp has no log surface whatsoever** — stdout and nothing else — and that
//! gap is reported rather than papered over.
//!
//! # What is in it
//!
//! Everything the process's own `RUST_LOG` filter admits, which is `info` and above by default. That is
//! deliberately more than siphon-sip's ring gives, which is warnings only: this is our process, so there
//! is no reason to throw the rest away. What it is not is history — a restart empties it, and it holds the
//! last [`CAPACITY`] records and no more.
//!
//! # What is kept out of it
//!
//! A record's message and its fields are rendered from a `tracing` event, so anything a peer sent that
//! reaches a log line reaches this: a `User-Agent`, a URI, a number. Every string is bounded by
//! [`LogRing::push`], and the API serialises it as JSON that a browser escapes. Nothing sensitive is
//! deliberately logged — a token, a password and a master key are never fields — but this makes no attempt
//! to redact, because a filter that claims to and misses one is worse than one that says it does not.
//!
//! The `tracing` layer that fills this lives in the binary, next to where the subscriber is built, so this
//! crate needs no subscriber dependency to hold the ring.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;

/// How many records the ring holds before the oldest is dropped.
///
/// Sized to be useful for the question an operator actually asks — "what happened on the last call?" —
/// and small enough that the whole ring is a few hundred kilobytes with every string at its ceiling. It is
/// a fixed constant rather than a setting because an operator who could raise it could make this process
/// hold memory, and the thing worth reading over a longer window is the capture, which is in Postgres with
/// a retention policy.
pub const CAPACITY: usize = 500;

/// The longest message or field value kept, in characters. See the note on attacker-influenced text above.
pub const MAX_TEXT_CHARS: usize = 2_000;

/// The most fields kept on one record.
pub const MAX_FIELDS: usize = 32;

/// The longest target (module path) kept, in characters.
const MAX_TARGET_CHARS: usize = 200;

/// One line of siphon-pbx's own log.
///
/// The same shape siphon-sip's admin API uses for its records, so the console renders one list for both
/// rather than two that drift apart. `call_id` is lifted out of the fields when the event carries one,
/// because it is what an operator correlates by, and it is absent rather than null when there is none.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LogRecord {
    /// Position in this process's log: one more than the record before it, from 0, and never reused. It is
    /// the cursor a reader pages and follows by, and it restarts at 0 with the process, which is what
    /// [`LogRing::epoch_ms`] is there to tell apart.
    pub seq: u64,
    /// Milliseconds since the epoch.
    pub timestamp_ms: u64,
    /// `ERROR` / `WARN` / `INFO` / `DEBUG` / `TRACE`, upper-case, as siphon-sip spells them.
    pub level: String,
    /// The emitting module path.
    pub target: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// The event's other fields, in call-site order, as name and rendered value.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<(String, String)>,
}

/// One event on its way into the ring, before it is bounded.
#[derive(Debug, Clone, Default)]
pub struct Incoming {
    pub timestamp_ms: u64,
    pub level: String,
    pub target: String,
    pub message: String,
    pub call_id: Option<String>,
    pub fields: Vec<(String, String)>,
}

/// The ring itself: shared between the `tracing` layer that fills it and the API that reads it.
#[derive(Debug)]
pub struct LogRing {
    records: Mutex<VecDeque<LogRecord>>,
    /// The `seq` the next record gets. Taken while the records lock is held, so `seq` order is push order.
    next_seq: AtomicU64,
    /// How many records have been dropped to make room, ever. Shown, so a reader is never left thinking
    /// the oldest record it can see is the oldest there was.
    dropped: AtomicU64,
    /// When this ring began, in milliseconds since the epoch: which process's `seq` space a cursor belongs
    /// to. A restarted process starts again at 0, so a cursor from before it would otherwise read as "no
    /// new lines" until the new sequence passed the old one, and then as a gap.
    epoch_ms: i64,
}

impl Default for LogRing {
    fn default() -> Self {
        let epoch_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
            .unwrap_or(0);
        Self::starting_at(epoch_ms)
    }
}

/// One page of the ring: the newest records that matched, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub records: Vec<LogRecord>,
    /// There are older matching records this page does not hold.
    pub older: bool,
    pub capacity: usize,
    /// How many records have been dropped to make room since this process started.
    pub dropped: u64,
    /// See [`LogRing::epoch_ms`].
    pub epoch_ms: i64,
}

/// What the ring holds right now.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Recent {
    /// Oldest first, as siphon-sip's admin API orders its own.
    pub records: Vec<LogRecord>,
    /// The ring's fixed size, so a reader can say "the last 500" rather than guessing.
    pub capacity: usize,
    /// How many records have been dropped to make room since this process started.
    pub dropped: u64,
}

impl LogRing {
    /// A ring that says it began at `epoch_ms`.
    pub fn starting_at(epoch_ms: i64) -> Self {
        Self {
            records: Mutex::new(VecDeque::new()),
            next_seq: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            epoch_ms,
        }
    }

    /// When this ring began, in milliseconds since the epoch. See the field.
    pub fn epoch_ms(&self) -> i64 {
        self.epoch_ms
    }

    /// Add one event, bounding every string on the way in and dropping the oldest record if the ring is
    /// full.
    ///
    /// Bounding happens here rather than in the layer so that nothing can put an unbounded record in: the
    /// ring's own memory ceiling is `CAPACITY` times the ceilings below, whatever the caller does.
    pub fn push(&self, event: Incoming) {
        let mut fields = event.fields;
        fields.truncate(MAX_FIELDS);
        let mut record = LogRecord {
            seq: 0,
            timestamp_ms: event.timestamp_ms,
            level: clamp(event.level, 16),
            target: clamp(event.target, MAX_TARGET_CHARS),
            message: clamp(event.message, MAX_TEXT_CHARS),
            call_id: event.call_id.map(|value| clamp(value, MAX_TARGET_CHARS)),
            fields: fields
                .into_iter()
                .map(|(name, value)| (clamp(name, 100), clamp(value, MAX_TEXT_CHARS)))
                .collect(),
        };
        let mut records = self.records();
        while records.len() >= CAPACITY {
            records.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        record.seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        records.push_back(record);
    }

    /// The whole ring, oldest first, optionally only records at `at_least` severity or above.
    ///
    /// The filter is applied on the way out rather than on the way in, so asking for errors does not
    /// discard everything else: the ring keeps whatever the process's own `RUST_LOG` admitted.
    pub fn recent(&self, at_least: Option<&str>) -> Recent {
        let page = self.page(at_least, None, CAPACITY);
        Recent {
            records: page.records,
            capacity: page.capacity,
            dropped: page.dropped,
        }
    }

    /// The newest `limit` records at `at_least` severity or above whose `seq` is below `before`, oldest
    /// first. `before` is the page cursor: the first `seq` of the page already read.
    pub fn page(&self, at_least: Option<&str>, before: Option<u64>, limit: usize) -> Page {
        let records = self.records();
        let ceiling = at_least.map(rank);
        let mut matching: Vec<LogRecord> = records
            .iter()
            .filter(|record| before.is_none_or(|before| record.seq < before))
            .filter(|record| match ceiling {
                Some(ceiling) => rank(&record.level) <= ceiling,
                None => true,
            })
            .cloned()
            .collect();
        let over = matching.len().saturating_sub(limit);
        matching.drain(..over);
        Page {
            records: matching,
            older: over > 0,
            capacity: CAPACITY,
            dropped: self.dropped.load(Ordering::Relaxed),
            epoch_ms: self.epoch_ms,
        }
    }

    /// A poisoned lock still holds every record, and a log reader is the last thing that should turn one
    /// panic into a second: the guard is taken back rather than propagated.
    fn records(&self) -> MutexGuard<'_, VecDeque<LogRecord>> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How severe a level name is; lower is more severe, so "at least WARN" is `rank <= rank("WARN")`.
///
/// Matched case-insensitively on the names `tracing` and siphon-sip both use. Anything unrecognised ranks
/// as the least severe, so a level nobody understands admits every record rather than silently showing an
/// empty log — the same rounding siphon-sip's own filter makes.
pub fn rank(level: &str) -> u8 {
    match level.to_ascii_uppercase().as_str() {
        "ERROR" => 0,
        "WARN" => 1,
        "INFO" => 2,
        "DEBUG" => 3,
        _ => 4,
    }
}

/// `value` cut to `limit` characters, never mid-character, with an ellipsis when anything was dropped.
fn clamp(value: String, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value;
    }
    let mut out: String = value.chars().take(limit).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(level: &str, message: &str) -> Incoming {
        Incoming {
            timestamp_ms: 1_759_000_000_000,
            level: level.to_owned(),
            target: "siphon_pbx_control::live".to_owned(),
            message: message.to_owned(),
            call_id: None,
            fields: Vec::new(),
        }
    }

    #[test]
    fn a_record_keeps_its_level_target_message_call_id_and_fields() {
        let ring = LogRing::default();
        ring.push(Incoming {
            call_id: Some("b2b-1".to_owned()),
            fields: vec![("code".to_owned(), "603".to_owned())],
            ..event("WARN", "the dial failed")
        });
        let recent = ring.recent(None);
        assert_eq!(recent.records.len(), 1);
        let record = &recent.records[0];
        assert_eq!(record.level, "WARN");
        assert_eq!(record.message, "the dial failed");
        assert_eq!(record.call_id.as_deref(), Some("b2b-1"));
        assert_eq!(record.fields, vec![("code".to_owned(), "603".to_owned())]);
        assert_eq!(record.target, "siphon_pbx_control::live");
    }

    #[test]
    fn a_record_with_no_call_id_or_fields_omits_them_rather_than_sending_nulls() {
        let ring = LogRing::default();
        ring.push(event("INFO", "listening"));
        let json = serde_json::to_string(&ring.recent(None).records[0]).expect("json");
        assert!(!json.contains("call_id"), "{json}");
        assert!(!json.contains("fields"), "{json}");
        // The positive control: when they are there they are serialised, so the absences above are the
        // skip attributes doing their work and not the fields never being set.
        ring.push(Incoming {
            call_id: Some("b2b-2".to_owned()),
            fields: vec![("peer".to_owned(), "192.0.2.7".to_owned())],
            ..event("INFO", "handed over")
        });
        let json = serde_json::to_string(&ring.recent(None).records[1]).expect("json");
        assert!(json.contains("\"call_id\":\"b2b-2\""), "{json}");
        assert!(
            json.contains("\"fields\":[[\"peer\",\"192.0.2.7\"]]"),
            "{json}"
        );
    }

    #[test]
    fn the_ring_drops_the_oldest_and_says_how_many_it_has_dropped() {
        let ring = LogRing::default();
        for index in 0..CAPACITY + 25 {
            ring.push(Incoming {
                fields: vec![("index".to_owned(), index.to_string())],
                ..event("INFO", "an event")
            });
        }
        let recent = ring.recent(None);
        // Bounded by construction: the whole reason this is a ring and not a Vec.
        assert_eq!(recent.records.len(), CAPACITY);
        assert_eq!(recent.capacity, CAPACITY);
        assert_eq!(recent.dropped, 25);
        // Oldest first, and the oldest 25 are the ones gone, so a reader is looking at the newest.
        assert_eq!(
            recent.records.first().map(|record| record.fields.clone()),
            Some(vec![("index".to_owned(), "25".to_owned())])
        );
        assert_eq!(
            recent.records.last().map(|record| record.fields.clone()),
            Some(vec![("index".to_owned(), (CAPACITY + 24).to_string())])
        );
    }

    #[test]
    fn a_level_filters_what_is_read_and_never_what_is_kept() {
        let ring = LogRing::default();
        ring.push(event("INFO", "routine"));
        ring.push(event("WARN", "worth a look"));
        ring.push(event("ERROR", "worth acting on"));
        assert_eq!(ring.recent(None).records.len(), 3);
        assert_eq!(ring.recent(Some("warn")).records.len(), 2);
        assert_eq!(ring.recent(Some("ERROR")).records.len(), 1);
        // The same ring still answers with everything afterwards, which is what shows the filter is on
        // the way out.
        assert_eq!(ring.recent(None).records.len(), 3);
        assert_eq!(
            ring.recent(Some("error"))
                .records
                .first()
                .map(|record| record.message.clone()),
            Some("worth acting on".to_owned())
        );
    }

    #[test]
    fn a_level_is_ranked_by_severity_and_an_unknown_one_admits_everything() {
        assert!(rank("ERROR") < rank("WARN"));
        assert!(rank("WARN") < rank("INFO"));
        assert!(rank("INFO") < rank("DEBUG"));
        assert_eq!(rank("warn"), rank("WARN"));
        // Least severe, so "at least <unknown>" keeps every record rather than none. The opposite
        // rounding would silently show an empty log, which reads as a healthy process.
        assert!(rank("nonsense") >= rank("DEBUG"));
        let ring = LogRing::default();
        ring.push(event("INFO", "routine"));
        assert_eq!(ring.recent(Some("nonsense")).records.len(), 1);
    }

    #[test]
    fn a_records_text_is_bounded_and_its_fields_are_capped_by_the_ring_itself() {
        let ring = LogRing::default();
        ring.push(Incoming {
            // A scanner's own `User-Agent` reaches a log line verbatim, so it is the size of this that
            // is bounded rather than its content.
            message: "x".repeat(MAX_TEXT_CHARS + 500),
            target: "t".repeat(MAX_TARGET_CHARS + 50),
            call_id: Some("c".repeat(500)),
            fields: (0..MAX_FIELDS + 10)
                .map(|index| (format!("field{index}"), "v".repeat(MAX_TEXT_CHARS + 1)))
                .collect(),
            ..event("WARN", "")
        });
        let record = ring.recent(None).records.remove(0);
        assert_eq!(record.message.chars().count(), MAX_TEXT_CHARS + 1);
        assert!(record.message.ends_with('…'));
        assert_eq!(record.target.chars().count(), MAX_TARGET_CHARS + 1);
        assert_eq!(
            record.call_id.as_deref().map(|value| value.chars().count()),
            Some(MAX_TARGET_CHARS + 1)
        );
        assert_eq!(record.fields.len(), MAX_FIELDS);
        for (_, value) in &record.fields {
            assert_eq!(value.chars().count(), MAX_TEXT_CHARS + 1);
        }
        // The positive control: a record under every ceiling comes back untouched, so the cuts above are
        // the bounds and not the clamp running on everything.
        let ring = LogRing::default();
        ring.push(Incoming {
            fields: vec![("code".to_owned(), "603".to_owned())],
            ..event("ERROR", "the dial failed")
        });
        let record = ring.recent(None).records.remove(0);
        assert_eq!(record.message, "the dial failed");
        assert_eq!(record.target, "siphon_pbx_control::live");
        assert_eq!(record.fields, vec![("code".to_owned(), "603".to_owned())]);
    }

    #[test]
    fn a_clamp_never_cuts_a_character_in_half() {
        assert_eq!(clamp("abc".to_owned(), 3), "abc");
        assert_eq!(clamp("abcd".to_owned(), 3), "abc…");
        // Four characters, eight bytes: a byte-wise cut would produce invalid UTF-8 and this does not.
        assert_eq!(clamp("ééée".to_owned(), 2), "éé…");
    }

    #[test]
    fn an_empty_ring_reads_as_empty_rather_than_as_an_error() {
        let ring = LogRing::default();
        let recent = ring.recent(None);
        assert!(recent.records.is_empty());
        assert_eq!(recent.dropped, 0);
        assert_eq!(recent.capacity, CAPACITY);
    }

    #[test]
    fn the_ring_holds_at_most_a_bounded_amount_of_memory_however_much_is_pushed() {
        // The steady-state bound stated as a number rather than as a claim: capacity times the per-record
        // ceilings. A change to any of the three has to be made here as well, deliberately.
        let ring = LogRing::default();
        for _ in 0..CAPACITY * 3 {
            ring.push(Incoming {
                message: "x".repeat(MAX_TEXT_CHARS),
                fields: (0..MAX_FIELDS)
                    .map(|index| (format!("f{index}"), "v".repeat(MAX_TEXT_CHARS)))
                    .collect(),
                ..event("WARN", "")
            });
        }
        let recent = ring.recent(None);
        assert_eq!(recent.records.len(), CAPACITY);
        assert_eq!(recent.dropped, (CAPACITY * 2) as u64);
        let bytes: usize = recent
            .records
            .iter()
            .map(|record| {
                record.message.len()
                    + record.target.len()
                    + record
                        .fields
                        .iter()
                        .map(|(name, value)| name.len() + value.len())
                        .sum::<usize>()
            })
            .sum();
        let ceiling =
            CAPACITY * (MAX_TARGET_CHARS + MAX_TEXT_CHARS * (MAX_FIELDS + 1) + 100 * MAX_FIELDS);
        assert!(
            bytes <= ceiling,
            "{bytes} bytes is over the {ceiling} ceiling"
        );
    }

    #[test]
    fn a_records_seq_counts_up_from_zero_and_is_never_reused_after_the_ring_drops_the_oldest() {
        let ring = LogRing::default();
        for index in 0..CAPACITY + 10 {
            ring.push(Incoming {
                fields: vec![("index".to_owned(), index.to_string())],
                ..event("INFO", "an event")
            });
        }
        let records = ring.recent(None).records;
        // The oldest ten went, and the ones that stayed kept the numbers they were given on the way in.
        assert_eq!(records.first().map(|record| record.seq), Some(10));
        assert_eq!(
            records.last().map(|record| record.seq),
            Some((CAPACITY + 9) as u64)
        );
        assert!(
            records
                .windows(2)
                .all(|pair| pair[1].seq == pair[0].seq + 1),
            "consecutive"
        );
    }

    #[test]
    fn a_page_is_the_newest_matching_records_below_the_cursor_and_says_there_are_older() {
        let ring = LogRing::default();
        for index in 0..10 {
            ring.push(event(
                if index % 2 == 0 { "INFO" } else { "WARN" },
                "a line",
            ));
        }
        let newest = ring.page(None, None, 4);
        assert_eq!(
            newest
                .records
                .iter()
                .map(|record| record.seq)
                .collect::<Vec<_>>(),
            vec![6, 7, 8, 9]
        );
        assert!(newest.older);
        // The cursor is the first seq already read; the page below it is the four before that.
        let below = ring.page(None, Some(6), 4);
        assert_eq!(
            below
                .records
                .iter()
                .map(|record| record.seq)
                .collect::<Vec<_>>(),
            vec![2, 3, 4, 5]
        );
        assert!(below.older);
        let last = ring.page(None, Some(2), 4);
        assert_eq!(
            last.records
                .iter()
                .map(|record| record.seq)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert!(!last.older, "nothing is below the first record");
        // The level is applied before the cut, so the page is the newest warnings and not the newest
        // records that then mostly get thrown away.
        let warnings = ring.page(Some("warn"), None, 2);
        assert_eq!(
            warnings
                .records
                .iter()
                .map(|record| record.seq)
                .collect::<Vec<_>>(),
            vec![7, 9]
        );
        assert!(warnings.older);
    }

    #[test]
    fn a_ring_says_when_it_began_so_a_cursor_from_another_process_can_be_told_apart() {
        let first = LogRing::starting_at(1_759_000_000_000);
        let second = LogRing::starting_at(1_759_000_090_000);
        first.push(event("INFO", "before the restart"));
        second.push(event("INFO", "after the restart"));
        // Both hand out seq 0: the number alone cannot say which process it belongs to.
        assert_eq!(first.page(None, None, 10).records[0].seq, 0);
        assert_eq!(second.page(None, None, 10).records[0].seq, 0);
        assert_eq!(first.page(None, None, 10).epoch_ms, 1_759_000_000_000);
        assert_ne!(first.epoch_ms(), second.epoch_ms());
        assert!(
            LogRing::default().epoch_ms() > 0,
            "a real ring reads the clock"
        );
    }
}
