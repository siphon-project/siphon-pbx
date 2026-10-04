//! Which extensions have dialogs, and which phones are watching them.
//!
//! Shared between the HTTP API, which accepts a subscription and asks for its first document, and the
//! control adapter, which is told a dialog changed and has to push to everyone watching — the same shape
//! `live_calls` and `voice_sessions` have, and the reason all three live in this crate rather than in
//! either of the two that use them.
//!
//! **In memory, deliberately, and this is the one design decision here worth defending.** Everything
//! held is derived from state that cannot outlive siphon-sip's own process: a subscription is a SIP
//! dialog siphon-sip holds and loses on restart, and a reported dialog state is one it is observing right
//! now. A table would persist an index to state that cannot persist, and then have to be reconciled
//! against a siphon-sip that had forgotten all of it. So no migration, and the cost is stated where it
//! falls — see [`SHORTEST_SUBSCRIPTION_SECS`] on what a siphon-pbx restart costs a lamp.
//!
//! **Keyed by address-of-record, not by organisation.** The control plane names the phone by its
//! registered AoR, and that string already carries the SIP domain, which is what identifies the
//! organisation. Resolving it to an organisation on the event path would be a database query per
//! reported state change — several per call — to learn something the subscription already settled.
//! Authorisation happens once, when the subscription is accepted, where there is a database to hand and
//! one query is nothing. Nothing here grants access; it is an index.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::dialog_info::{self, Dialog, DialogState};

/// How many address-of-records this node tracks dialogs or watchers for before it refuses a new one.
///
/// 2000 is the same ceiling siphon-sip's own subscribe store uses, and it is far above anything this
/// product reaches: an entry exists only while an extension has a live dialog or a live watcher, so the
/// bound is on concurrency, not on the size of the organisation.
pub const MAX_TRACKED: usize = 2000;

/// How many dialogs one extension is tracked with at once. A phone with a call, a second on hold and a
/// third alerting is three; past this the document would be reporting a fault rather than a phone.
pub const MAX_DIALOGS_PER_EXTENSION: usize = 16;

/// How many subscriptions this node holds in total, matching siphon-sip's own cap so the two agree about
/// when to start refusing.
pub const MAX_SUBSCRIPTIONS: usize = 2000;

/// The shortest subscription this grants, and the reason it is not RFC 6665's hour.
///
/// **A siphon-pbx restart loses this index while siphon-sip keeps its subscribe dialogs**, so until each
/// phone's next refresh there is nobody to push a change to and a lamp is stuck as it was. That window is
/// the granted expiry, so it is deliberately short — five minutes of a wrong lamp after a restart, not an
/// hour of one. Message-waiting can afford the hour because it keeps its index in the database; this
/// cannot, for the reason in the module comment.
///
/// **Do not raise this to match message-waiting's.** The number is the blind window.
pub const SHORTEST_SUBSCRIPTION_SECS: u32 = 60;

/// The longest subscription this grants. See [`SHORTEST_SUBSCRIPTION_SECS`] for why it is not longer.
pub const LONGEST_SUBSCRIPTION_SECS: u32 = 300;

/// The key one extension is tracked under, from an address-of-record as the control plane spells it.
///
/// **Both sides of this feature have to agree on one spelling or the lamp silently never lights**, and
/// they do not start out agreeing: siphon-sip's registrar keeps a non-default port in its own AoR key, so
/// a phone registered over TLS is `sip:201@host:5061` there, while a subscription names the extension and
/// the organisation's SIP domain and so builds `sip:201@host`. Keying on either spelling raw would mean a
/// reported state and the subscription watching it never meet — and nothing would fail, which is the
/// expensive kind. This is the same mismatch that made a directly-dialled extension unreachable once
/// before, found only on a live call.
///
/// So: the port is dropped, the host is lowercased, any URI parameters go, and the `sip:` prefix is
/// normalised. `None` for something that names no extension at all.
pub fn key_for_aor(aor: &str) -> Option<String> {
    // Brackets come off before the scheme, not after: the other way round leaves the `sip:` inside the
    // user part of an angle-bracketed URI and keys it as `sip:sip:201@…`, which is its own silent
    // mismatch. Caught by the test below rather than by reading this.
    let bracketless = aor.trim().trim_start_matches('<').trim_end_matches('>');
    let without_scheme = bracketless
        .strip_prefix("sip:")
        .or_else(|| bracketless.strip_prefix("sips:"))
        .unwrap_or(bracketless);
    // A `;transport=tls` or any other URI parameter is not part of the identity.
    let bare = without_scheme.split(';').next().unwrap_or_default();
    let (user, host) = bare.split_once('@')?;
    if user.is_empty() || host.is_empty() {
        return None;
    }
    // An IPv6 host is bracketed, so only a colon outside brackets is a port.
    let host = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((inside, _)) => format!("[{inside}]"),
            None => return None,
        },
        None => host.split(':').next().unwrap_or_default().to_owned(),
    };
    if host.is_empty() {
        return None;
    }
    Some(format!("sip:{user}@{}", host.to_ascii_lowercase()))
}

/// The key for an extension of an organisation, as a subscription names it.
pub fn key_for_extension(extension: &str, realm: &str) -> String {
    format!("sip:{extension}@{}", realm.to_ascii_lowercase())
}

/// A document to send to one subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// The subscribe dialog siphon-sip handed out, which is what the push names.
    pub dialog: String,
    /// The body, already rendered.
    pub body: String,
}

/// Why a subscription was not recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// This node already holds as many subscriptions as it will.
    Full,
}

/// One phone's subscription to one extension.
#[derive(Debug)]
struct Subscription {
    /// The version of the next document this subscription is sent (RFC 4235 counts per subscription).
    version: u64,
    /// When siphon-sip's grant runs out. Held so a phone that simply vanished does not leave a
    /// subscription nothing will ever push to: siphon-sip reaps its own dialog, and a push would learn
    /// that from a 404 — but only if there is ever another push, and an extension that stays idle gives
    /// no reason for one. Without this, such an entry would sit here until the process restarted, and a
    /// node full of them would start refusing subscriptions that should have been accepted.
    expires_at: Instant,
}

#[derive(Debug, Default)]
struct Watched {
    /// The extension's live dialogs, by the notifier's dialog id (siphon-sip's leg id).
    dialogs: HashMap<String, Dialog>,
    /// The subscribe dialogs watching it.
    watchers: HashMap<String, Subscription>,
}

impl Watched {
    fn is_empty(&self) -> bool {
        self.dialogs.is_empty() && self.watchers.is_empty()
    }
}

#[derive(Debug, Default)]
struct Inner {
    /// By address-of-record.
    watched: HashMap<String, Watched>,
    /// Total subscriptions across every AoR, so the cap does not need a walk to check.
    subscriptions: usize,
}

/// The dialog state of watched extensions, and who is watching.
#[derive(Debug, Default)]
pub struct DialogPresence {
    inner: Mutex<Inner>,
}

impl DialogPresence {
    /// A reported state change, and the documents it owes every phone watching that extension.
    ///
    /// Each watcher gets its own document because the version counts per subscription (RFC 4235 section
    /// 4.1): two phones watching one extension are two sequences, and a phone uses the number to spot a
    /// notification that arrived out of order.
    ///
    /// **A terminated dialog is reported once and then forgotten**, which is what puts a lamp out exactly
    /// once: the document returned here still names it `terminated`, and it is gone from the next one. An
    /// extension whose last dialog ended is then idle, and its entry is dropped — that is what makes the
    /// store drain rather than grow one entry per call ever placed.
    pub fn record(&self, aor: &str, dialog: Dialog, now: Instant) -> Vec<Notification> {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        prune(&mut inner, now);
        let terminated = dialog.state == DialogState::Terminated;
        if !inner.watched.contains_key(aor) {
            // A state for an extension nothing is tracking yet. Terminated is the one case worth
            // ignoring rather than admitting: there is nothing to put out, and admitting it would mean
            // creating an entry only to drop it again below.
            if terminated {
                return Vec::new();
            }
            if inner.watched.len() >= MAX_TRACKED {
                tracing::warn!(
                    aor,
                    tracked = inner.watched.len(),
                    "this node already tracks as many extensions' dialogs as it will, so this one's \
                     state is not recorded and a phone watching it will not be told until a slot frees"
                );
                return Vec::new();
            }
            inner.watched.insert(aor.to_owned(), Watched::default());
        }
        let Some(entry) = inner.watched.get_mut(aor) else {
            return Vec::new();
        };

        if terminated {
            entry.dialogs.remove(&dialog.id);
        } else if entry.dialogs.contains_key(&dialog.id)
            || entry.dialogs.len() < MAX_DIALOGS_PER_EXTENSION
        {
            entry.dialogs.insert(dialog.id.clone(), dialog.clone());
        } else {
            tracing::warn!(
                aor,
                dialogs = entry.dialogs.len(),
                "an extension reported more concurrent dialogs than this release tracks; the newest is \
                 not shown"
            );
        }

        // Rendered from the dialogs as they now stand, plus the terminated one if that is what this was:
        // a lamp has to be told the call ended, and it has already been removed above.
        let mut shown: Vec<Dialog> = entry.dialogs.values().cloned().collect();
        if terminated {
            shown.push(dialog);
        }
        // Stable order, so two documents of the same state are the same bytes and a phone is not asked to
        // re-read a reordering as a change.
        shown.sort_by(|left, right| left.id.cmp(&right.id));

        let mut notifications = Vec::with_capacity(entry.watchers.len());
        let mut watchers: Vec<String> = entry.watchers.keys().cloned().collect();
        watchers.sort();
        for subscription in watchers {
            let Some(held) = entry.watchers.get_mut(&subscription) else {
                continue;
            };
            let body = dialog_info::document(aor, held.version, &shown);
            held.version += 1;
            notifications.push(Notification {
                dialog: subscription,
                body,
            });
        }

        let drained = entry.is_empty();
        if drained {
            inner.watched.remove(aor);
        }
        notifications
    }

    /// Record a subscription and give it its first document, which is the extension's state right now.
    ///
    /// The first document is sent on every accepted SUBSCRIBE including a refresh (RFC 6665 section
    /// 4.1.2.3), which is also what makes a lamp come right after any hiccup: a phone that missed a
    /// change is correct again at its next refresh without anybody reconciling anything.
    ///
    /// An extension with no dialogs yields the idle document, so a lamp starts dark rather than unset.
    pub fn subscribed(
        &self,
        aor: &str,
        subscription: &str,
        granted: Duration,
        now: Instant,
    ) -> Result<Notification, Refusal> {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        prune(&mut inner, now);
        let refreshing = inner
            .watched
            .get(aor)
            .is_some_and(|entry| entry.watchers.contains_key(subscription));
        // A refresh is already counted and is served even at the cap: refusing a phone its own refresh
        // the moment the node fills would take the whole estate dark rather than leave it as it was.
        if !refreshing {
            if inner.subscriptions >= MAX_SUBSCRIPTIONS {
                return Err(Refusal::Full);
            }
            if !inner.watched.contains_key(aor) && inner.watched.len() >= MAX_TRACKED {
                return Err(Refusal::Full);
            }
            inner.subscriptions += 1;
        }
        let entry = inner.watched.entry(aor.to_owned()).or_default();
        let held = entry
            .watchers
            .entry(subscription.to_owned())
            .or_insert(Subscription {
                version: 0,
                expires_at: now + granted,
            });
        // A refresh moves the deadline out; it does not restart the version sequence, because the phone
        // is the same subscriber and would read a number going backwards as a notification out of order.
        held.expires_at = now + granted;
        let version = held.version;
        held.version += 1;
        let mut shown: Vec<Dialog> = entry.dialogs.values().cloned().collect();
        shown.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(Notification {
            dialog: subscription.to_owned(),
            body: dialog_info::document(aor, version, &shown),
        })
    }

    /// Forget a subscription: it lapsed, the phone unsubscribed, or a push found it gone.
    ///
    /// Idempotent, because the three ways it can happen race each other.
    pub fn ended(&self, aor: &str, subscription: &str) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut removed = false;
        let mut drained = false;
        if let Some(entry) = inner.watched.get_mut(aor) {
            removed = entry.watchers.remove(subscription).is_some();
            drained = entry.is_empty();
        }
        if removed {
            inner.subscriptions = inner.subscriptions.saturating_sub(1);
        }
        if drained {
            inner.watched.remove(aor);
        }
    }

    /// Forget a subscription without knowing which extension it watched.
    ///
    /// A push is answered "gone" by siphon-sip naming only the subscribe dialog, and the adapter that
    /// has to act on that holds the AoR — but a sweep does not, so this exists for it. Linear in the
    /// tracked extensions, which is why the AoR-bearing form above is what the hot paths use.
    pub fn forget_subscription(&self, subscription: &str) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut emptied = Vec::new();
        for (aor, entry) in inner.watched.iter_mut() {
            if entry.watchers.remove(subscription).is_some() {
                emptied.push(aor.clone());
            }
        }
        let removed = emptied.len();
        inner.subscriptions = inner.subscriptions.saturating_sub(removed);
        for aor in emptied {
            if inner.watched.get(&aor).is_some_and(Watched::is_empty) {
                inner.watched.remove(&aor);
            }
        }
    }

    /// Drop every subscription whose grant has run out, and any extension left with nothing.
    ///
    /// Called on the ordinary paths already; exposed so a sweep can run it on a node where nothing is
    /// happening, which is exactly the case a lapsed subscription would otherwise sit in for ever.
    pub fn prune_expired(&self, now: Instant) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        prune(&mut inner, now);
    }

    /// How much this is holding: tracked extensions, and subscriptions across them.
    ///
    /// For the leak gate, and for the operator console to show rather than guess.
    pub fn held(&self) -> (usize, usize) {
        let inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        (inner.watched.len(), inner.subscriptions)
    }
}

/// Drop lapsed subscriptions, and any extension left holding neither a dialog nor a watcher.
///
/// A free function rather than a method so the paths that already hold the lock can call it.
fn prune(inner: &mut Inner, now: Instant) {
    let mut emptied = Vec::new();
    for (aor, entry) in inner.watched.iter_mut() {
        let before = entry.watchers.len();
        entry.watchers.retain(|_, held| held.expires_at > now);
        inner.subscriptions = inner
            .subscriptions
            .saturating_sub(before - entry.watchers.len());
        if entry.is_empty() {
            emptied.push(aor.clone());
        }
    }
    for aor in emptied {
        inner.watched.remove(&aor);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialog_info::{DialogDirection, DialogIdentity};

    const AOR: &str = "sip:201@pbx.example.test";
    /// What siphon-sip granted. Every test passes its own instant, so nothing here waits on a clock.
    const GRANT: Duration = Duration::from_secs(300);

    fn dialog(id: &str, state: DialogState) -> Dialog {
        Dialog {
            id: id.to_owned(),
            call_id: format!("{id}@siphon.invalid"),
            local_tag: None,
            remote_tag: Some("abc".to_owned()),
            direction: DialogDirection::Recipient,
            state,
            remote: DialogIdentity {
                uri: "sip:+15550199@carrier.example.test".to_owned(),
                display_name: None,
            },
        }
    }

    #[test]
    fn a_subscription_starts_with_the_extensions_state_right_now() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        // Nothing happening: the lamp starts dark, from a document rather than from nothing.
        let first = presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("accepted");
        assert!(!first.body.contains("<dialog "), "{}", first.body);
        assert!(first.body.contains("version=\"0\""));

        // A call already in progress when a phone subscribes: it must light at once, not at the next
        // change, or a lamp is dark for the length of a call nobody told it about.
        presence.record(AOR, dialog("leg-1", DialogState::Confirmed), now);
        let second = presence
            .subscribed(AOR, "sub-2", GRANT, now)
            .expect("accepted");
        assert!(
            second.body.contains("<state>confirmed</state>"),
            "{}",
            second.body
        );
    }

    #[test]
    fn every_watcher_of_one_extension_is_told_on_its_own_version_sequence() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("accepted");
        presence
            .subscribed(AOR, "sub-2", GRANT, now)
            .expect("accepted");
        // Both took version 0 as their first document, so both are now at 1.
        let told = presence.record(AOR, dialog("leg-1", DialogState::Early), now);
        assert_eq!(told.len(), 2, "both watchers are told");
        for notification in &told {
            assert!(
                notification.body.contains("version=\"1\""),
                "each sequence advanced on its own: {}",
                notification.body
            );
            assert!(notification.body.contains("<state>early</state>"));
        }
        // And the next change advances each again rather than restarting.
        let told = presence.record(AOR, dialog("leg-1", DialogState::Confirmed), now);
        for notification in &told {
            assert!(
                notification.body.contains("version=\"2\""),
                "{}",
                notification.body
            );
        }
    }

    #[test]
    fn a_refresh_moves_the_deadline_without_restarting_the_version_sequence() {
        // A phone refreshing is the same subscriber. A version going backwards reads to it as a
        // notification that arrived out of order, which is exactly what the number exists to detect.
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("accepted");
        let refreshed = presence
            .subscribed(AOR, "sub-1", GRANT, now + Duration::from_secs(120))
            .expect("a refresh is accepted");
        assert!(
            refreshed.body.contains("version=\"1\""),
            "the sequence carried on: {}",
            refreshed.body
        );
        assert_eq!(
            presence.held(),
            (1, 1),
            "a refresh is not a second subscription"
        );
        // And it really did move the deadline: past the original grant it is still held.
        presence.prune_expired(now + GRANT + Duration::from_secs(1));
        assert_eq!(presence.held(), (1, 1), "the refreshed deadline held");
    }

    #[test]
    fn a_dialog_that_ends_is_reported_terminated_once_and_then_gone() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("accepted");
        presence.record(AOR, dialog("leg-1", DialogState::Early), now);

        let ending = presence.record(AOR, dialog("leg-1", DialogState::Terminated), now);
        assert_eq!(ending.len(), 1);
        assert!(
            ending[0].body.contains("<state>terminated</state>"),
            "the lamp is told the call ended: {}",
            ending[0].body
        );

        // Reported once: the next document the same watcher gets names no dialog at all.
        let after = presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("still subscribed");
        assert!(
            !after.body.contains("<dialog "),
            "terminated was reported twice: {}",
            after.body
        );
    }

    #[test]
    fn the_store_drains_to_baseline_after_a_complete_call_and_an_ended_subscription() {
        // The leak gate. A store that grows one entry per call ever placed is the fault this catches,
        // and it is the same rule siphon-sip's own per-session stores are held to.
        let presence = DialogPresence::default();
        let now = Instant::now();
        assert_eq!(presence.held(), (0, 0), "baseline");

        for round in 0..50 {
            let subscription = format!("sub-{round}");
            presence
                .subscribed(AOR, &subscription, GRANT, now)
                .expect("accepted");
            presence.record(AOR, dialog("leg-a", DialogState::Early), now);
            presence.record(AOR, dialog("leg-a", DialogState::Confirmed), now);
            presence.record(AOR, dialog("leg-a", DialogState::Terminated), now);
            presence.ended(AOR, &subscription);
        }
        assert_eq!(
            presence.held(),
            (0, 0),
            "the store did not drain after complete calls and ended subscriptions"
        );
    }

    #[test]
    fn a_subscription_nobody_ever_unsubscribed_lapses_rather_than_sitting_there() {
        // The leak this cannot learn about any other way. A phone that simply vanished leaves siphon-sip
        // to reap its dialog, and a push would find out from a 404 — but only if there is ever another
        // push, and an extension that stays idle gives no reason for one. Without the deadline this
        // entry sits here until the process restarts, and a node full of them refuses subscriptions it
        // should accept.
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence
            .subscribed(AOR, "gone-away", GRANT, now)
            .expect("accepted");
        assert_eq!(presence.held(), (1, 1));

        presence.prune_expired(now + GRANT - Duration::from_secs(1));
        assert_eq!(presence.held(), (1, 1), "not before its grant runs out");

        presence.prune_expired(now + GRANT + Duration::from_secs(1));
        assert_eq!(presence.held(), (0, 0), "and gone once it has");
    }

    #[test]
    fn a_call_that_ends_with_nobody_watching_leaves_nothing_behind() {
        // The other half of draining: dialog state is tracked whether or not anyone is watching, so that
        // a phone subscribing mid-call sees it. That tracking has to clear up too.
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence.record(AOR, dialog("leg-1", DialogState::Early), now);
        assert_eq!(presence.held(), (1, 0), "tracked while it is up");
        presence.record(AOR, dialog("leg-1", DialogState::Terminated), now);
        assert_eq!(presence.held(), (0, 0), "and gone when it ends");
    }

    #[test]
    fn a_terminated_state_for_an_extension_nothing_tracks_creates_no_entry() {
        // A restart, or a report that outlived its call. There is nothing to put out, and admitting it
        // would be a slow leak of entries created only to be dropped.
        let presence = DialogPresence::default();
        let now = Instant::now();
        assert!(
            presence
                .record(AOR, dialog("leg-1", DialogState::Terminated), now)
                .is_empty()
        );
        assert_eq!(presence.held(), (0, 0));
    }

    #[test]
    fn subscriptions_are_capped_and_a_refresh_is_not_counted_again() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        for index in 0..MAX_SUBSCRIPTIONS {
            let aor = format!("sip:{}@pbx.example.test", 200 + index % 50);
            presence
                .subscribed(&aor, &format!("sub-{index}"), GRANT, now)
                .expect("under the cap");
        }
        assert_eq!(presence.held().1, MAX_SUBSCRIPTIONS);
        assert_eq!(
            presence.subscribed(AOR, "one-too-many", GRANT, now),
            Err(Refusal::Full),
            "past the cap a new subscription is refused"
        );
        // A refresh of one already held is served even at the cap — otherwise every phone would be
        // refused its own refresh the moment the node filled up, and the estate would go dark rather
        // than stay as it was.
        presence
            .subscribed("sip:200@pbx.example.test", "sub-0", GRANT, now)
            .expect("a refresh is served at the cap");
        assert_eq!(
            presence.held().1,
            MAX_SUBSCRIPTIONS,
            "and is not counted twice"
        );
    }

    #[test]
    fn one_extensions_concurrent_dialogs_are_bounded() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("accepted");
        for index in 0..MAX_DIALOGS_PER_EXTENSION + 5 {
            presence.record(
                AOR,
                dialog(&format!("leg-{index:03}"), DialogState::Early),
                now,
            );
        }
        let told = presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("still subscribed");
        assert_eq!(
            told.body.matches("<dialog ").count(),
            MAX_DIALOGS_PER_EXTENSION,
            "the bound held"
        );
    }

    #[test]
    fn a_subscription_can_be_forgotten_without_naming_the_extension_it_watched() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        presence
            .subscribed(AOR, "sub-1", GRANT, now)
            .expect("accepted");
        presence.record(AOR, dialog("leg-1", DialogState::Early), now);
        assert_eq!(presence.held(), (1, 1));
        presence.forget_subscription("sub-1");
        assert_eq!(
            presence.held(),
            (1, 0),
            "the dialog is still up, the watcher is gone"
        );
        presence.record(AOR, dialog("leg-1", DialogState::Terminated), now);
        assert_eq!(presence.held(), (0, 0));
    }

    #[test]
    fn the_registrars_spelling_of_an_aor_and_a_subscriptions_land_on_one_key() {
        // The bug this exists to stop, and it has happened before on a live call: siphon-sip's registrar
        // keeps the TLS port in its own AoR key, while a subscription builds the portless form from the
        // extension and the organisation's SIP domain. Keyed raw, a reported state and the subscription
        // watching it never meet and nothing fails.
        let subscription = key_for_extension("201", "pbx.example.test");
        for reported in [
            "sip:201@pbx.example.test",
            "sip:201@pbx.example.test:5061",
            "sip:201@PBX.Example.Test",
            "sips:201@pbx.example.test:5061",
            "sip:201@pbx.example.test;transport=tls",
            "<sip:201@pbx.example.test:5060>",
        ] {
            assert_eq!(
                key_for_aor(reported).as_deref(),
                Some(subscription.as_str()),
                "{reported} did not land on the subscription's key"
            );
        }
        // And a different extension still lands somewhere else, or the normalisation would be collapsing
        // everything onto one lamp.
        assert_ne!(
            key_for_aor("sip:202@pbx.example.test").as_deref(),
            Some(subscription.as_str())
        );
        // As does the same extension number in another organisation, which is the cross-tenant case.
        assert_ne!(
            key_for_aor("sip:201@other.example.test").as_deref(),
            Some(subscription.as_str())
        );
    }

    #[test]
    fn an_aor_that_names_no_extension_has_no_key() {
        for unusable in ["", "sip:", "sip:@host", "sip:201@", "201", "sip:201"] {
            assert_eq!(key_for_aor(unusable), None, "{unusable:?}");
        }
        // An IPv6 host keeps its brackets and loses only the port.
        assert_eq!(
            key_for_aor("sip:201@[2001:db8::1]:5061").as_deref(),
            Some("sip:201@[2001:db8::1]")
        );
    }

    #[test]
    fn two_extensions_are_tracked_apart() {
        let presence = DialogPresence::default();
        let now = Instant::now();
        let other = "sip:202@pbx.example.test";
        presence
            .subscribed(AOR, "sub-201", GRANT, now)
            .expect("accepted");
        presence
            .subscribed(other, "sub-202", GRANT, now)
            .expect("accepted");
        let told = presence.record(AOR, dialog("leg-1", DialogState::Confirmed), now);
        assert_eq!(told.len(), 1, "only 201's watcher");
        assert_eq!(told[0].dialog, "sub-201");
        assert!(told[0].body.contains("entity=\"sip:201@pbx.example.test\""));
    }
}
