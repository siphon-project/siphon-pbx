//! The control plane's dialog-state events, turned into what a watching phone is told.
//!
//! siphon-sip reports the RFC 4235 state of every dialog a registered extension has — B2BUA calls and
//! proxied INVITEs alike — as an application-level `DialogStateChanged` event, which an app receives by
//! listing `dialog` in its `events`. Each one is recorded against the extension and pushed to every
//! phone watching it.
//!
//! **Why the state comes from here and not from this crate's own call actors.** siphon-pbx sees one
//! outcome for a whole forked dial, so it cannot say which member of a ring group is ringing, which
//! answered and which was cancelled — and that is exactly what a busy lamp shows. siphon-sip watches
//! each leg's own dialog, so it can. Deriving the state here from a dial's outcome would give a lamp
//! that is right for a single extension and wrong for every ring group, which is worse than none.
//!
//! **Nothing here is inferred.** A state or a direction this release does not recognise is dropped with
//! a warning rather than defaulted: an unknown state read as idle puts a lamp out during a live call,
//! and read as confirmed leaves it lit on an idle phone. Leaving the lamp as it was is the safe failure,
//! and the phone's next subscription refresh corrects it anyway.

use std::sync::Arc;
use std::time::Instant;

use siphon_control_client::proto::sip::DialogStateChangedPayload;
use siphon_pbx_core::dialog_info::{Dialog, DialogDirection, DialogIdentity, DialogState};
use siphon_pbx_core::dialog_presence::{self, DialogPresence};
use siphon_pbx_core::message_waiting::{Notifier, Pushed};

/// Records reported dialog state and tells the phones watching.
#[derive(Clone)]
pub struct Presence {
    store: Arc<DialogPresence>,
    /// Where siphon-sip's script serves the route that performs the NOTIFY. `None` on a deployment
    /// whose shared token is not configured, which is the same deployment where no subscription can be
    /// accepted — so there is nobody to tell, and recording state would be bookkeeping for its own sake.
    notifier: Option<Arc<Notifier>>,
}

impl std::fmt::Debug for Presence {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Presence")
            .field("pushes", &self.notifier.is_some())
            .finish()
    }
}

impl Presence {
    pub fn new(store: Arc<DialogPresence>, notifier: Option<Arc<Notifier>>) -> Self {
        Self { store, notifier }
    }

    /// Whether this will do anything at all, which is whether it can reach siphon-sip to push.
    pub fn serves_lamps(&self) -> bool {
        self.notifier.is_some()
    }

    /// One reported dialog state: record it, and tell every phone watching that extension.
    ///
    /// Cannot fail its caller. A push that does not arrive is logged and the subscription left alone —
    /// its next refresh carries the current state. A push answered "gone" drops the subscription, which
    /// is how a phone that stopped refreshing, or a siphon-sip that restarted, is cleaned up.
    pub async fn dialog_state_changed(&self, payload: DialogStateChangedPayload) {
        let Some(notifier) = self.notifier.as_deref() else {
            return;
        };
        let Some(key) = dialog_presence::key_for_aor(&payload.aor) else {
            tracing::debug!(
                aor = payload.aor,
                "a dialog state named an address-of-record that is not an extension's"
            );
            return;
        };
        // Tokens, not guesses. The payload's own strings are the control plane's vocabulary and a
        // release of siphon-sip may grow it, so one this release cannot place leaves the lamp as it is.
        let state = match DialogState::parse(payload.state.as_str()) {
            Some(state) => state,
            None => {
                tracing::warn!(
                    aor = payload.aor,
                    state = ?payload.state,
                    "a dialog state this release does not know; leaving the lamp as it is rather than \
                     guessing what it means"
                );
                return;
            }
        };
        let direction = match DialogDirection::parse(payload.direction.as_str()) {
            Some(direction) => direction,
            None => {
                tracing::warn!(
                    aor = payload.aor,
                    direction = ?payload.direction,
                    "a dialog direction this release does not know; leaving the lamp as it is rather \
                     than showing a call as ringing for the wrong party"
                );
                return;
            }
        };

        let dialog = Dialog {
            id: payload.leg_id.clone(),
            call_id: payload.call_id.clone(),
            local_tag: payload.local_tag.clone(),
            remote_tag: payload.remote_tag.clone(),
            direction,
            state,
            remote: DialogIdentity {
                uri: payload.remote_identity.uri.clone(),
                display_name: payload.remote_identity.display_name.clone(),
            },
        };
        let notifications = self.store.record(&key, dialog, Instant::now());
        if notifications.is_empty() {
            return;
        }
        tracing::debug!(
            extension = key,
            state = state.as_str(),
            direction = direction.as_str(),
            leg = payload.leg_id,
            watchers = notifications.len(),
            "telling the phones watching this extension"
        );
        for notification in notifications {
            match notifier
                .notify_dialog_state(&notification.dialog, &notification.body)
                .await
            {
                Pushed::Sent => {}
                Pushed::Gone => {
                    // siphon-sip does not hold that subscribe dialog any more. Dropping it here is what
                    // stops this pushing to it for the rest of its granted expiry.
                    tracing::debug!(
                        extension = key,
                        dialog = notification.dialog,
                        "a phone's subscription is gone, so it is dropped"
                    );
                    self.store.ended(&key, &notification.dialog);
                }
                Pushed::Failed(reason) => {
                    tracing::warn!(
                        extension = key,
                        dialog = notification.dialog,
                        reason,
                        "a dialog-state NOTIFY could not be pushed; the subscription stands and its \
                         next refresh carries the current state"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_control_client::proto::sip::{
        DialogDirection as WireDirection, DialogIdentity as WireIdentity, DialogState as WireState,
    };

    fn payload(state: WireState, direction: WireDirection) -> DialogStateChangedPayload {
        DialogStateChangedPayload {
            aor: "sip:201@pbx.example.test:5061".to_owned(),
            state,
            direction,
            leg_id: "leg-1".to_owned(),
            call_id: "b2b-1@siphon.invalid".to_owned(),
            local_tag: None,
            remote_tag: Some("abc".to_owned()),
            remote_identity: WireIdentity {
                uri: "sip:+15550199@carrier.example.test".to_owned(),
                display_name: None,
            },
        }
    }

    /// With no notifier there is nobody to push to, so nothing is recorded either.
    #[tokio::test]
    async fn without_a_way_to_reach_siphon_sip_nothing_is_recorded() {
        let store = Arc::new(DialogPresence::default());
        let presence = Presence::new(Arc::clone(&store), None);
        assert!(!presence.serves_lamps());
        presence
            .dialog_state_changed(payload(WireState::Early, WireDirection::Recipient))
            .await;
        assert_eq!(store.held(), (0, 0), "no bookkeeping for its own sake");
    }

    /// The registrar's spelling of the AoR, with its TLS port, reaches the key a subscription built.
    ///
    /// The whole feature turns on this and it would fail silently: the state is recorded under one
    /// string, the subscription under another, and the lamp simply never lights.
    #[test]
    fn the_reported_aor_is_keyed_the_way_a_subscription_keyed_it() {
        let reported = payload(WireState::Early, WireDirection::Recipient);
        assert_eq!(
            dialog_presence::key_for_aor(&reported.aor).as_deref(),
            Some(dialog_presence::key_for_extension("201", "pbx.example.test").as_str())
        );
    }
}

#[cfg(test)]
mod initiator_tests {
    //! Does *this* side drop a call an extension placed?
    //!
    //! It does not, and that matters for where the fault lies. The end-to-end run measured that no
    //! dialog state reaches a watcher while the extension it watches places a call, and there were only
    //! two candidates: siphon-sip never reported it, or siphon-pbx received it and threw it away. This
    //! excludes the second by construction, so the measurement is about the report never arriving.
    use super::*;
    use siphon_control_client::proto::sip::DialogDirection as WireDirection;
    use siphon_pbx_core::dialog_presence::key_for_extension;
    use std::time::Duration;

    #[test]
    fn a_call_the_extension_places_is_pushed_to_its_watchers_exactly_as_one_it_receives_is() {
        let store = Arc::new(DialogPresence::default());
        let key = key_for_extension("202", "office.test");
        let now = Instant::now();
        store
            .subscribed(&key, "sub-1", Duration::from_secs(300), now)
            .expect("a watcher");

        // The same event in both directions, differing only in `direction`. Both have to reach the
        // watcher, or this side would be the reason the initiator case is dark.
        for direction in [WireDirection::Initiator, WireDirection::Recipient] {
            let dialog = Dialog {
                id: "leg-1".to_owned(),
                call_id: "b2b-1@siphon.invalid".to_owned(),
                local_tag: Some("phone".to_owned()),
                remote_tag: Some("server".to_owned()),
                direction: DialogDirection::parse(direction.as_str()).expect("a known direction"),
                state: DialogState::Early,
                remote: DialogIdentity {
                    uri: "sip:+15550188@carrier.example.test".to_owned(),
                    display_name: None,
                },
            };
            let told = store.record(&key, dialog, now);
            assert_eq!(told.len(), 1, "{direction:?} reached no watcher");
            assert!(
                told[0]
                    .body
                    .contains(&format!("direction=\"{}\"", direction.as_str())),
                "{direction:?} was not rendered: {}",
                told[0].body
            );
        }
    }

    #[test]
    fn the_address_of_record_a_phone_placed_call_names_is_keyed_like_any_other() {
        // The other way this side could have lost it: siphon-sip names the caller's leg by the AoR its
        // From header resolved to, which is spelt as the registrar holds it. Keyed the same as a call
        // the phone receives, so the direction cannot be what decides whether the key matches.
        let wanted = key_for_extension("202", "office.test");
        for reported in [
            "sip:202@office.test",
            "sip:202@office.test:5061",
            "sip:202@office.test;transport=udp",
        ] {
            assert_eq!(
                dialog_presence::key_for_aor(reported).as_deref(),
                Some(wanted.as_str()),
                "{reported}"
            );
        }
    }

    /// The direction tokens the control plane uses are both ones this release knows, so neither can be
    /// dropped as unrecognised. `initiator` being unknown here would look exactly like it never arriving.
    #[test]
    fn both_directions_the_control_plane_sends_are_recognised() {
        assert_eq!(
            DialogDirection::parse(WireDirection::Initiator.as_str()),
            Some(DialogDirection::Initiator)
        );
        assert_eq!(
            DialogDirection::parse(WireDirection::Recipient.as_str()),
            Some(DialogDirection::Recipient)
        );
    }
}
