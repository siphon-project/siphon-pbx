//! What the live adapter is doing, as numbers: whether it is connected to siphon-sip's control plane,
//! and what became of the calls handed over.
//!
//! Atomics the adapter updates and a scrape or the system page reads. Every label has a fixed set of
//! values, so the metrics text stays small and is written by hand like the rest.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// How a handed-over call ended, as counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    /// No published flow claims the dialled number.
    UnknownNumber,
    /// Nothing claimed the number and the call came from a source no organisation has any
    /// relationship with, so it was abandoned without being answered. The counter an operator reads
    /// to see whether the port is being swept, and the only per-probe record kept.
    Dropped,
    /// The dialled number's flow could not be looked up.
    LookupFailed,
    /// The call was to or from an organisation the operator has disabled, and was refused.
    OrganisationDisabled,
    /// The call reached an organisation whose own access rules refuse the address it came from, and was
    /// refused.
    AccessRefused,
    /// The call's source is at a place the deployment's own country and network rules refuse, and it was
    /// refused.
    GeoRefused,
    /// The call came in over a trunk already at one of its call limits, and was refused `503`
    /// ([`crate::trunk_slots`]).
    TrunkAtLimit,
    /// siphon-sip's handover could not be read.
    Unreadable,
    /// siphon-pbx reconnected and no longer had the call's flow state.
    LostOnRestart,
    /// siphon-sip ended the call before its flow was looked up.
    EndedBeforeFlow,
    /// The flow hung up.
    HungUp,
    /// The caller hung up while the flow ran.
    CallerHungUp,
    /// The flow could not continue, or a step could not be carried out.
    FlowError,
    /// A person answered.
    Answered,
    /// The caller left a message.
    VoicemailLeft,
    /// The caller reached a mailbox and left nothing.
    NoMessageLeft,
    /// The flow refused the call.
    Rejected,
    /// The call was placed out through a trunk and answered.
    DialledOut,
    /// An S-CSCF handed the call over on ISC and it was handed back unchanged: a served user nobody
    /// has bound, or a number nothing here claims for an organisation with no outbound flow.
    ContinuedSession,
    /// Another node's signed hop: this node rang the phone registered here that the hop named, and the
    /// calling node owns the call.
    ClusterHop,
    /// A call carrying a hop header that was not a node's — from outside the cluster network, signed
    /// under another key, stale, replayed, or naming a node that is not a live member — dropped without
    /// an answer. The counter an operator reads to see whether someone is forging hops.
    ClusterHopRefused,
    /// A voice bot transferred the caller, cold or by REFER.
    Transferred,
    /// A recording session another PBX sent (SIPREC) was recorded and kept as a call.
    SiprecRecorded,
    /// A recording session was refused before it was answered: a domain nobody has, an organisation that
    /// has not switched SIPREC on, or a source it does not list.
    SiprecRefused,
    /// A recording session was taken and could not be recorded or kept.
    SiprecFailed,
    /// A call presenting a web-call token was refused or dropped before it reached any flow. Which reason
    /// is counted beside it, on `siphon_pbx_web_calls_refused_total`.
    WebCallRefused,
}

/// Why a call presenting a web-call token was refused, as counted on `siphon_pbx_web_calls_refused_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebCallRefusal {
    /// No such token: dropped without an answer.
    Unknown,
    /// Already used by a call.
    Used,
    /// Past its lifetime.
    Expired,
    /// Presented to another organisation's domain than the one it was issued to.
    WrongOrganisation,
    /// The organisation has as many web calls up as it may.
    OverLimit,
    /// The flow it names has no published version.
    Unpublished,
    /// The flow it names no longer exists.
    FlowDeleted,
    /// The organisation is disabled.
    OrganisationDisabled,
    /// The organisation's own access rules refuse the browser's address.
    AccessRefused,
    /// The deployment's country and network rules refuse the browser's address.
    GeoRefused,
    /// The token could not be checked: the database failed.
    Failed,
}

impl WebCallRefusal {
    /// Every reason, in the order the counters keep them.
    pub const ALL: [Self; 11] = [
        Self::Unknown,
        Self::Used,
        Self::Expired,
        Self::WrongOrganisation,
        Self::OverLimit,
        Self::Unpublished,
        Self::FlowDeleted,
        Self::OrganisationDisabled,
        Self::AccessRefused,
        Self::GeoRefused,
        Self::Failed,
    ];

    /// The metrics label value.
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Used => "used",
            Self::Expired => "expired",
            Self::WrongOrganisation => "wrong_organisation",
            Self::OverLimit => "over_limit",
            Self::Unpublished => "unpublished",
            Self::FlowDeleted => "flow_deleted",
            Self::OrganisationDisabled => "organisation_disabled",
            Self::AccessRefused => "access_refused",
            Self::GeoRefused => "geo_refused",
            Self::Failed => "failed",
        }
    }

    fn slot(self) -> usize {
        Self::ALL
            .iter()
            .position(|reason| *reason == self)
            .unwrap_or_default()
    }
}

impl CallOutcome {
    /// Every outcome, in the order the counters keep them.
    pub const ALL: [Self; 26] = [
        Self::UnknownNumber,
        Self::Dropped,
        Self::LookupFailed,
        Self::OrganisationDisabled,
        Self::AccessRefused,
        Self::GeoRefused,
        Self::TrunkAtLimit,
        Self::Unreadable,
        Self::LostOnRestart,
        Self::EndedBeforeFlow,
        Self::HungUp,
        Self::CallerHungUp,
        Self::FlowError,
        Self::Answered,
        Self::VoicemailLeft,
        Self::NoMessageLeft,
        Self::Rejected,
        Self::DialledOut,
        Self::ContinuedSession,
        Self::ClusterHop,
        Self::ClusterHopRefused,
        Self::Transferred,
        Self::SiprecRecorded,
        Self::SiprecRefused,
        Self::SiprecFailed,
        Self::WebCallRefused,
    ];

    /// The metrics label value.
    pub fn label(self) -> &'static str {
        match self {
            Self::UnknownNumber => "unknown_number",
            Self::Dropped => "dropped",
            Self::LookupFailed => "lookup_failed",
            Self::OrganisationDisabled => "organisation_disabled",
            Self::AccessRefused => "access_refused",
            Self::GeoRefused => "geo_refused",
            Self::TrunkAtLimit => "trunk_at_limit",
            Self::Unreadable => "unreadable",
            Self::LostOnRestart => "lost_on_restart",
            Self::EndedBeforeFlow => "ended_before_flow",
            Self::HungUp => "hung_up",
            Self::CallerHungUp => "caller_hung_up",
            Self::FlowError => "flow_error",
            Self::Answered => "answered",
            Self::VoicemailLeft => "voicemail_left",
            Self::NoMessageLeft => "no_message_left",
            Self::Rejected => "rejected",
            Self::DialledOut => "dialled_out",
            Self::ContinuedSession => "continued_session",
            Self::ClusterHop => "cluster_hop",
            Self::ClusterHopRefused => "cluster_hop_refused",
            Self::Transferred => "transferred",
            Self::SiprecRecorded => "siprec_recorded",
            Self::SiprecRefused => "siprec_refused",
            Self::SiprecFailed => "siprec_failed",
            Self::WebCallRefused => "web_call_refused",
        }
    }

    fn slot(self) -> usize {
        Self::ALL
            .iter()
            .position(|outcome| *outcome == self)
            .unwrap_or_default()
    }
}

/// The final responses counted by their own code; any other code counts as `other`.
pub const COUNTED_CODES: [u16; 3] = [404, 480, 500];
/// The refused flow commands counted by name; any other name counts as `other`.
pub const COUNTED_COMMANDS: [&str; 6] = [
    "answer",
    "play",
    "play_tone",
    "ring",
    "record",
    "join_queue",
];

/// The live adapter's counters.
#[derive(Debug, Default)]
pub struct LiveCalls {
    configured: AtomicBool,
    connected: AtomicBool,
    connect_failures: AtomicU64,
    started: AtomicU64,
    in_progress: AtomicU64,
    ended: [AtomicU64; CallOutcome::ALL.len()],
    responses: [AtomicU64; COUNTED_CODES.len() + 1],
    unsupported: [AtomicU64; COUNTED_COMMANDS.len() + 1],
    web_refused: [AtomicU64; WebCallRefusal::ALL.len()],
    web_reconciled: AtomicU64,
    sharing_node_id: AtomicU64,
    /// Seconds translated, per organisation, counted as each translated stretch closes.
    translation_seconds: std::sync::Mutex<std::collections::BTreeMap<String, u64>>,
}

/// The counters at one moment.
///
/// Serialised for the operator console's System view as well as rendered into the Prometheus exposition,
/// from the same snapshot, so the page and the scrape cannot disagree about a number.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LiveCallsSnapshot {
    /// Whether this process is set up to take live calls at all.
    pub configured: bool,
    /// Whether the control plane answered the last time it was asked.
    pub connected: bool,
    pub connect_failures: u64,
    pub started: u64,
    pub in_progress: u64,
    pub ended: Vec<(&'static str, u64)>,
    pub responses: Vec<(String, u64)>,
    pub unsupported: Vec<(&'static str, u64)>,
    /// Calls presenting a web-call token that were refused or dropped, by reason.
    pub web_refused: Vec<(&'static str, u64)>,
    /// Web-call tokens this node released because no live call answered to them.
    pub web_reconciled: u64,
    /// Other running processes that have shared this one's node id for longer than a rolling upgrade takes.
    pub processes_sharing_node_id: u64,
    /// Seconds this process has had calls translated for, by organisation id, counted as each translated
    /// stretch closes. One entry per organisation that has had any.
    pub translation_seconds: Vec<(String, u64)>,
}

impl LiveCalls {
    /// How many other processes have shared this one's node id past the drain window (0 when none).
    pub fn set_processes_sharing_node_id(&self, count: u64) {
        self.sharing_node_id.store(count, Ordering::Relaxed);
    }

    /// A translated stretch of a call of `organisation` closed after `seconds`.
    ///
    /// Counted per organisation because that is what a reseller bills by. A counter that only rises, as a
    /// Prometheus counter must: nothing here ever subtracts.
    pub fn translated(&self, organisation: &str, seconds: u64) {
        if seconds == 0 {
            return;
        }
        let mut totals = self
            .translation_seconds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let total = totals.entry(organisation.to_owned()).or_insert(0);
        *total = total.saturating_add(seconds);
    }

    /// `released` web-call tokens of this node were released as lost by the periodic reconcile.
    pub fn web_calls_reconciled(&self, released: u64) {
        self.web_reconciled.fetch_add(released, Ordering::Relaxed);
    }

    /// A call presenting a web-call token was refused or dropped for `reason`.
    pub fn web_call_refused(&self, reason: WebCallRefusal) {
        if let Some(counter) = self.web_refused.get(reason.slot()) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// This process takes live calls.
    pub fn set_configured(&self) {
        self.configured.store(true, Ordering::Relaxed);
    }

    /// Whether the control plane answered the last time it was asked.
    pub fn set_connected(&self, connected: bool) {
        self.connected.store(connected, Ordering::Relaxed);
    }

    /// Connecting to the control plane failed.
    pub fn connect_failed(&self) {
        self.connect_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// A call was handed over.
    pub fn call_started(&self) {
        self.started.fetch_add(1, Ordering::Relaxed);
        self.in_progress.fetch_add(1, Ordering::Relaxed);
    }

    /// A handed-over call is over: how, the final response siphon-pbx sent if any, and the flow
    /// commands the connected siphon-sip could not carry out.
    pub fn call_ended(&self, outcome: CallOutcome, final_code: Option<u16>, unsupported: &[&str]) {
        // A compare-and-swap loop rather than a named helper: the standard library renamed its
        // helper for this between releases, and this form builds on either side of the rename.
        let mut current = self.in_progress.load(Ordering::Relaxed);
        while let Err(seen) = self.in_progress.compare_exchange_weak(
            current,
            current.saturating_sub(1),
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            current = seen;
        }
        if let Some(counter) = self.ended.get(outcome.slot()) {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(code) = final_code {
            let slot = COUNTED_CODES
                .iter()
                .position(|counted| *counted == code)
                .unwrap_or(COUNTED_CODES.len());
            if let Some(counter) = self.responses.get(slot) {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
        for command in unsupported {
            let slot = COUNTED_COMMANDS
                .iter()
                .position(|counted| counted == command)
                .unwrap_or(COUNTED_COMMANDS.len());
            if let Some(counter) = self.unsupported.get(slot) {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Read every counter.
    pub fn snapshot(&self) -> LiveCallsSnapshot {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        LiveCallsSnapshot {
            configured: self.configured.load(Ordering::Relaxed),
            connected: self.connected.load(Ordering::Relaxed),
            connect_failures: load(&self.connect_failures),
            started: load(&self.started),
            in_progress: load(&self.in_progress),
            ended: CallOutcome::ALL
                .iter()
                .zip(&self.ended)
                .map(|(outcome, counter)| (outcome.label(), load(counter)))
                .collect(),
            responses: COUNTED_CODES
                .iter()
                .map(u16::to_string)
                .chain(std::iter::once("other".to_owned()))
                .zip(&self.responses)
                .map(|(code, counter)| (code, load(counter)))
                .collect(),
            unsupported: COUNTED_COMMANDS
                .iter()
                .copied()
                .chain(std::iter::once("other"))
                .zip(&self.unsupported)
                .map(|(command, counter)| (command, load(counter)))
                .collect(),
            web_refused: WebCallRefusal::ALL
                .iter()
                .zip(&self.web_refused)
                .map(|(reason, counter)| (reason.label(), load(counter)))
                .collect(),
            web_reconciled: load(&self.web_reconciled),
            processes_sharing_node_id: load(&self.sharing_node_id),
            translation_seconds: self
                .translation_seconds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .map(|(organisation, seconds)| (organisation.clone(), *seconds))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count<T: PartialEq>(pairs: &[(T, u64)], key: T) -> u64 {
        pairs
            .iter()
            .find(|(label, _)| *label == key)
            .map_or(0, |(_, value)| *value)
    }

    #[test]
    fn translated_seconds_add_up_per_organisation_and_a_zero_stretch_adds_nothing() {
        let live = LiveCalls::default();
        assert!(live.snapshot().translation_seconds.is_empty());
        live.translated("org-a", 30);
        live.translated("org-b", 5);
        live.translated("org-a", 12);
        live.translated("org-c", 0);
        assert_eq!(
            live.snapshot().translation_seconds,
            vec![("org-a".to_owned(), 42), ("org-b".to_owned(), 5)],
            "an organisation with no translated time has no entry"
        );
    }

    #[test]
    fn calls_in_progress_drain_back_to_zero_once_every_started_call_ends() {
        let live = LiveCalls::default();
        for _ in 0..3 {
            live.call_started();
        }
        assert_eq!(live.snapshot().in_progress, 3);
        live.call_ended(CallOutcome::HungUp, Some(480), &[]);
        live.call_ended(CallOutcome::FlowError, Some(500), &["answer"]);
        live.call_ended(CallOutcome::UnknownNumber, Some(404), &[]);
        let snapshot = live.snapshot();
        assert_eq!(snapshot.started, 3);
        assert_eq!(snapshot.in_progress, 0);
        live.call_ended(CallOutcome::HungUp, None, &[]);
        assert_eq!(
            live.snapshot().in_progress,
            0,
            "an unmatched end never wraps below zero"
        );
    }

    #[test]
    fn every_outcome_has_its_own_counter() {
        let live = LiveCalls::default();
        for outcome in CallOutcome::ALL {
            live.call_started();
            live.call_ended(outcome, None, &[]);
        }
        let snapshot = live.snapshot();
        for outcome in CallOutcome::ALL {
            assert_eq!(count(&snapshot.ended, outcome.label()), 1, "{outcome:?}");
        }
    }

    #[test]
    fn every_web_call_refusal_has_its_own_counter_and_a_distinct_label() {
        let live = LiveCalls::default();
        for reason in WebCallRefusal::ALL {
            live.web_call_refused(reason);
        }
        // One of them counted twice, so a counter that ignored its reason could not read as all ones.
        live.web_call_refused(WebCallRefusal::Expired);
        let snapshot = live.snapshot();
        for reason in WebCallRefusal::ALL {
            let expected = if reason == WebCallRefusal::Expired {
                2
            } else {
                1
            };
            assert_eq!(
                count(&snapshot.web_refused, reason.label()),
                expected,
                "{reason:?}"
            );
        }
        let labels: std::collections::BTreeSet<_> = WebCallRefusal::ALL
            .iter()
            .map(|reason| reason.label())
            .collect();
        assert_eq!(labels.len(), WebCallRefusal::ALL.len());
    }

    #[test]
    fn codes_and_commands_outside_the_counted_sets_count_as_other() {
        let live = LiveCalls::default();
        live.call_ended(CallOutcome::FlowError, Some(500), &["ring", "transfer"]);
        live.call_ended(CallOutcome::HungUp, Some(486), &[]);
        let snapshot = live.snapshot();
        assert_eq!(count(&snapshot.responses, "500".to_owned()), 1);
        assert_eq!(count(&snapshot.responses, "other".to_owned()), 1);
        assert_eq!(count(&snapshot.unsupported, "ring"), 1);
        assert_eq!(count(&snapshot.unsupported, "other"), 1);
    }

    #[test]
    fn connection_state_is_reported_as_last_set() {
        let live = LiveCalls::default();
        assert!(!live.snapshot().configured);
        live.set_configured();
        live.set_connected(true);
        live.connect_failed();
        let snapshot = live.snapshot();
        assert!(snapshot.configured);
        assert!(snapshot.connected);
        assert_eq!(snapshot.connect_failures, 1);
        live.set_connected(false);
        assert!(!live.snapshot().connected);
    }
}
