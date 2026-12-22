//! The control-plane connection, and the calls it hands over.
//!
//! One supervisor per process keeps the connection to siphon-sip's control plane up, turns each
//! handed-over call into an actor task, and counts what becomes of it. A refused token or an
//! unreachable siphon-sip never stops the process: the API and the UI keep working, and the
//! supervisor keeps trying.

use std::sync::Arc;
use std::time::Duration;

use siphon_control_client::proto::sip::SipEvent;
use siphon_control_client::{AppEvent, Call, ClientConfig, ControlError, SipClient};
use siphon_pbx_core::live_calls::{CallOutcome, LiveCalls};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::actor::{self, CallSummary, Ending, FlowEnding, Handover, MAILBOX_DEPTH, Services};
use crate::control::CallControl;
use crate::incoming;
use crate::live::{LiveCall, pump_events, pump_siprec_events};
use crate::originate::{ControlSlot, Originator, Reattachments};
use crate::presence::Presence;
use crate::registration_sync::{self, Change, RegistrationRail, RegistrationStore, Update};
use crate::siprec;

/// How long the first retry waits.
const FIRST_RETRY: Duration = Duration::from_secs(1);
/// The longest wait between retries.
const LONGEST_RETRY: Duration = Duration::from_secs(30);
/// How long to wait after siphon-sip refused the token: retrying sooner would change nothing.
const REFUSED_TOKEN_RETRY: Duration = Duration::from_secs(60);
/// How often the connection is checked for the connected gauge.
const PROBE_EVERY: Duration = Duration::from_secs(15);
/// How long calls still running at shutdown get to finish.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Where the control plane is and how to authenticate.
#[derive(Clone)]
pub struct Settings {
    pub url: String,
    pub app: String,
    pub token: String,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Settings")
            .field("url", &self.url)
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

/// What lets calls be placed through the API: the slot the connection is published in, and what a channel
/// this side placed is handed back to after a reconnect.
#[derive(Clone)]
pub struct Placing {
    pub slot: Arc<ControlSlot>,
    pub originator: Originator,
}

/// Keep the control plane connected and run every handed-over call, until `shutdown` turns true. While
/// it is connected, this node's registration state is kept in step with its siphon-sip in `registrations`.
pub async fn supervise(
    settings: Settings,
    services: Services,
    live: Arc<LiveCalls>,
    placing: Placing,
    registrations: Arc<dyn RegistrationStore>,
    mut shutdown: watch::Receiver<bool>,
) {
    live.set_configured();
    let mut retry = Retry::default();
    let mut calls = JoinSet::new();
    while !*shutdown.borrow() {
        let config = ClientConfig::new(&settings.url, &settings.app, &settings.token);
        let connected = tokio::select! {
            result = SipClient::connect(config) => result,
            _ = shutdown.changed() => break,
        };
        let client = match connected {
            Ok(client) => Arc::new(client),
            Err(error) => {
                live.connect_failed();
                let wait = retry.after(&error);
                if matches!(error, ControlError::Unauthorized { .. }) {
                    tracing::error!(url = %settings.url, app = %settings.app, %error, "siphon-sip refused the control plane token; check the token file matches siphon-sip's configuration");
                } else {
                    tracing::warn!(url = %settings.url, %error, retry_in_secs = wait.as_secs(), "cannot reach siphon-sip's control plane");
                }
                tokio::select! {
                    () = tokio::time::sleep(wait) => continue,
                    _ = shutdown.changed() => break,
                }
            }
        };
        // Attach the call stream before anything else awaits: the client drops a call that arrives
        // before a stream is attached, and siphon-sip then answers it 503.
        let mut handed_over = client.calls();
        retry.reset();
        live.set_connected(true);
        // Published once the call stream is attached, so a call placed through the API from here on is
        // placed on this connection, and its events reach it.
        placing.slot.set(Some(Arc::clone(&client)));
        tracing::info!(url = %settings.url, app = %settings.app, "connected to siphon-sip's control plane");
        let probe = tokio::spawn(probe(Arc::clone(&client), Arc::clone(&live)));
        // The application-level events this app subscribed to, which concern the deployment rather than
        // any one call and so reach no call's stream. Attached before `run()` drives the connection, and
        // through the app event handler rather than the call handler's: taking the generic event sink
        // would replace the facade's own router and silently stop every call.
        //
        // There is one app event handler, so it sorts each event onto the channel of the task that
        // follows its class. Each task runs on its own, aborted with the connection like the probe:
        // handling a dialog state is an HTTP push to siphon-sip and handling a registration is a database
        // write, and neither may sit in the loop that accepts calls, nor wait on the other.
        let (dialog_states, dialog_receiver) = mpsc::unbounded_channel();
        let (registration_changes, registration_receiver) = mpsc::unbounded_channel();
        let reconnected = registration_changes.clone();
        client.set_app_event_handler(move |event| {
            route_app_event(event, &dialog_states, &registration_changes);
        });
        // Events pushed while the client was away are not replayed, so what is kept from them is read
        // again the moment it says the connection is back, before any event of the new one.
        client.set_reconnect_handler(move |instance_epoch| {
            route_reconnect(instance_epoch.as_deref(), &reconnected);
        });
        let lamps = tokio::spawn(watch_dialog_state(
            dialog_receiver,
            services.presence.clone(),
        ));
        // The whole state is read as the task starts, which is this connection's first read.
        let following = tokio::spawn(registration_sync::follow(
            Arc::clone(&client) as Arc<dyn RegistrationRail>,
            Arc::clone(&registrations),
            registration_receiver,
        ));

        let finished = {
            let running = client.run();
            tokio::pin!(running);
            loop {
                tokio::select! {
                    result = &mut running => break result,
                    call = handed_over.next() => match call {
                        // A channel this side placed, handed back on a new connection: it is the call's own
                        // driver's, not a handed-over call's, and not one to count twice.
                        Some(call) if call.is_reattached() && Reattachments::is_ours(call.channel_id()) => {
                            let originator = placing.originator.clone();
                            calls.spawn(async move { originator.reattached(call).await });
                        }
                        Some(call) => {
                            live.call_started();
                            calls.spawn(handle(call, services.clone(), Arc::clone(&live)));
                        }
                        None => break Ok(()),
                    },
                    Some(joined) = calls.join_next() => {
                        if let Err(error) = joined {
                            tracing::error!(%error, "a call's task ended abnormally");
                        }
                    }
                    _ = shutdown.changed() => {
                        client.shutdown();
                        break Ok(());
                    }
                }
            }
        };
        placing.slot.set(None);
        probe.abort();
        lamps.abort();
        following.abort();
        live.set_connected(false);
        if let Err(error) = finished {
            live.connect_failed();
            let wait = retry.after(&error);
            tracing::error!(%error, retry_in_secs = wait.as_secs(), "the control plane connection ended");
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                _ = shutdown.changed() => break,
            }
        }
    }

    let drained = tokio::time::timeout(SHUTDOWN_GRACE, async {
        while calls.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tracing::warn!(
            remaining = calls.len(),
            "calls still running at shutdown are left to siphon-sip's control-loss policy"
        );
        calls.abort_all();
    }
    live.set_connected(false);
}

/// Tell the registration task the control connection is back. A task that has stopped is not an error.
fn route_reconnect(
    instance_epoch: Option<&str>,
    registration_changes: &mpsc::UnboundedSender<Update>,
) {
    tracing::info!(?instance_epoch, "reconnected to siphon-sip's control plane");
    let _ = registration_changes.send(Update::Reconnected);
}

/// Hand one application-level event to the task that follows its class. A class nothing here follows is
/// left alone: `events` decides which arrive, and a release of siphon-sip may publish one this release
/// does not read. A task that has stopped (one that has nothing to do on this deployment) is not an error.
fn route_app_event(
    event: AppEvent,
    dialog_states: &mpsc::UnboundedSender<AppEvent>,
    registration_changes: &mpsc::UnboundedSender<Update>,
) {
    match event.kind {
        SipEvent::DialogStateChanged => {
            let _ = dialog_states.send(event);
        }
        SipEvent::RegistrationChanged | SipEvent::RegistrantChanged => match Change::of(&event) {
            Some(change) => {
                let _ = registration_changes.send(Update::Change(change));
            }
            // Not one this release can read, so it cannot be applied; the next one that can is out of
            // order with it and reads the whole state again, which is what puts this right.
            None => {
                tracing::warn!(event = %event.frame.event, "a registration event could not be read")
            }
        },
        _ => {}
    }
}

/// Forward every reported dialog state to the phones watching that extension, until the connection ends.
///
/// Each one is handled in order rather than spawned per event: they are the states of one deployment's
/// dialogs and a later state of the same dialog must not overtake an earlier one, which is exactly what
/// a lamp stuck the wrong way round looks like. The push is bounded by its own timeout, so one slow
/// answer delays the next report rather than stalling anything that takes calls.
///
/// Events this app did not subscribe to, and ones it has no use for, are ignored here rather than
/// refused: `events` is what decides which arrive, and a release of siphon-sip may publish a class this
/// one does not read.
async fn watch_dialog_state(mut events: mpsc::UnboundedReceiver<AppEvent>, presence: Presence) {
    if !presence.serves_lamps() {
        // Nothing can be pushed, so nothing is worth draining for. The subscriptions that would have
        // been told cannot be accepted on this deployment either.
        return;
    }
    while let Some(event) = events.recv().await {
        if let Some(payload) = event.dialog_state() {
            presence.dialog_state_changed(payload).await;
        }
    }
}

/// Ask the control plane something harmless now and then, so the connected gauge follows the
/// connection through the client's own reconnects.
async fn probe(client: Arc<SipClient>, live: Arc<LiveCalls>) {
    let mut every = tokio::time::interval(PROBE_EVERY);
    loop {
        every.tick().await;
        live.set_connected(client.describe().await.is_ok());
    }
}

/// One handed-over call, from the handover to its end.
async fn handle(call: Call, services: Services, live: Arc<LiveCalls>) {
    let sip_call_id = call.sip_call_id().unwrap_or_default().to_owned();
    if let Some(outcome) = recording_session(&call, &sip_call_id, &services).await {
        live.call_ended(siprec::counted(outcome), None, &[]);
        return;
    }
    let control = LiveCall::new(call.clone());
    if call.is_reattached() {
        tracing::error!(%sip_call_id, "siphon-pbx reconnected and no longer has this call's flow state; rejecting it 500");
        let _ = refuse(&control, &sip_call_id).await;
        release_lost_web_call(&services, &sip_call_id).await;
        live.call_ended(CallOutcome::LostOnRestart, Some(500), &[]);
        return;
    }
    let incoming = match incoming::parse(call.payload()) {
        Ok(incoming) => incoming,
        Err(error) => {
            tracing::error!(%sip_call_id, %error, "cannot read siphon-sip's handover; rejecting the call 500");
            let _ = refuse(&control, &sip_call_id).await;
            live.call_ended(CallOutcome::Unreadable, Some(500), &[]);
            return;
        }
    };
    let (sender, mailbox) = mpsc::channel(MAILBOX_DEPTH);
    // The actor keeps a sender of its own: a voice bot's report arrives over siphon-pbx's own HTTP API
    // rather than the control plane, and is carried into this same mailbox so everything that happens to
    // a call reaches it in one place and in order.
    let pump = tokio::spawn(pump_events(call, sender.clone()));
    let handover = Handover {
        sip_call_id,
        call: incoming,
    };
    let summary = actor::run(handover, &control, mailbox, sender, &services).await;
    pump.abort();
    count(&live, &summary);
}

/// A SIPREC recording session, from its offer to its record, or one this app took before a restart. `None`
/// for a channel that is neither, which is an ordinary call. See [`crate::siprec`].
async fn recording_session(
    call: &Call,
    sip_call_id: &str,
    services: &Services,
) -> Option<siprec::Outcome> {
    let payload = call.payload();
    let taken = call
        .is_reattached()
        .then(|| siprec::Taken::from_snapshot(payload))
        .flatten();
    if taken.is_none() && (call.is_reattached() || !siprec::is_offer(payload)) {
        return None;
    }
    let session = services.siprec_services();
    let control = LiveCall::new(call.clone());
    let (sender, mailbox) = mpsc::channel(MAILBOX_DEPTH);
    let pump = tokio::spawn(pump_siprec_events(call.clone(), sender));
    let outcome = match taken {
        Some(taken) => siprec::resume(sip_call_id, &taken, mailbox, &session).await,
        None => match siprec::parse_offer(sip_call_id, payload) {
            Ok(offer) => siprec::run(offer, &control, mailbox, &session).await,
            Err(error) => {
                tracing::error!(sip_call_id, %error, "cannot read siphon-sip's SIPREC offer; refusing it 400");
                if let Err(error) =
                    siprec::SiprecControl::reject(&control, 400, "Bad Request").await
                {
                    tracing::warn!(sip_call_id, %error, "the refusal did not go through");
                }
                siprec::Outcome::Failed
            }
        },
    };
    pump.abort();
    Some(outcome)
}

/// Free the organisation's slot of a web call this process refused after a restart: the process that spent
/// its token is gone, and nothing else would release it before that process's instance stops beating. A call
/// that presented no token matches no row and costs nothing.
async fn release_lost_web_call(services: &Services, sip_call_id: &str) {
    match services
        .resolver
        .release_refused_reattach(
            services.live_calls.node(),
            sip_call_id,
            services.clock.now(),
        )
        .await
    {
        Ok(0) => {}
        Ok(released) => tracing::warn!(
            %sip_call_id,
            released,
            "released the web-call token of a call lost on restart"
        ),
        Err(error) => tracing::error!(
            %sip_call_id,
            %error,
            "a web-call token of a call lost on restart could not be released; the startup reconcile or the leader's sweep releases it"
        ),
    }
}

async fn refuse(control: &dyn CallControl, sip_call_id: &str) -> Result<(), ()> {
    control
        .reject(500, "Server Internal Error")
        .await
        .map_err(|error| {
            tracing::warn!(%sip_call_id, %error, "the rejection did not go through");
        })
}

fn count(live: &LiveCalls, summary: &CallSummary) {
    if let Ending::WebCallRefused(reason) = summary.ending {
        live.web_call_refused(reason);
    }
    live.call_ended(
        outcome_of(summary.ending),
        summary.final_code,
        &summary.unsupported,
    );
}

fn outcome_of(ending: Ending) -> CallOutcome {
    match ending {
        Ending::UnknownNumber => CallOutcome::UnknownNumber,
        Ending::Dropped => CallOutcome::Dropped,
        Ending::LookupFailed => CallOutcome::LookupFailed,
        Ending::OrganisationDisabled => CallOutcome::OrganisationDisabled,
        Ending::AccessRefused => CallOutcome::AccessRefused,
        Ending::GeoRefused => CallOutcome::GeoRefused,
        Ending::TrunkAtLimit => CallOutcome::TrunkAtLimit,
        Ending::EndedBeforeFlow => CallOutcome::EndedBeforeFlow,
        Ending::ContinuedSession => CallOutcome::ContinuedSession,
        Ending::ClusterHop => CallOutcome::ClusterHop,
        Ending::ClusterHopRefused => CallOutcome::ClusterHopRefused,
        Ending::WebCallRefused(_) => CallOutcome::WebCallRefused,
        Ending::Flow(FlowEnding::HungUp) => CallOutcome::HungUp,
        Ending::Flow(FlowEnding::CallerHungUp) => CallOutcome::CallerHungUp,
        Ending::Flow(FlowEnding::FlowError) => CallOutcome::FlowError,
        Ending::Flow(FlowEnding::Answered) => CallOutcome::Answered,
        Ending::Flow(FlowEnding::VoicemailLeft) => CallOutcome::VoicemailLeft,
        Ending::Flow(FlowEnding::NoMessageLeft) => CallOutcome::NoMessageLeft,
        Ending::Flow(FlowEnding::Rejected) => CallOutcome::Rejected,
        Ending::Flow(FlowEnding::DialledOut) => CallOutcome::DialledOut,
        Ending::Flow(FlowEnding::Transferred) => CallOutcome::Transferred,
    }
}

/// How long to wait before trying the control plane again.
#[derive(Debug)]
struct Retry {
    next: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self { next: FIRST_RETRY }
    }
}

impl Retry {
    fn after(&mut self, error: &ControlError) -> Duration {
        if matches!(error, ControlError::Unauthorized { .. }) {
            return REFUSED_TOKEN_RETRY;
        }
        let wait = self.next;
        self.next = (self.next * 2).min(LONGEST_RETRY);
        wait
    }

    fn reset(&mut self) {
        self.next = FIRST_RETRY;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_call_is_counted_under_its_own_outcome_and_answers_with_no_code() {
        let summary = CallSummary {
            ending: Ending::Dropped,
            final_code: None,
            unsupported: Vec::new(),
        };
        assert_eq!(outcome_of(summary.ending), CallOutcome::Dropped);
        let live = LiveCalls::default();
        live.call_started();
        count(&live, &summary);
        let snapshot = live.snapshot();
        assert_eq!(
            snapshot
                .ended
                .iter()
                .filter(|(_, value)| *value > 0)
                .collect::<Vec<_>>(),
            vec![&("dropped", 1)]
        );
        // The response counters are how an operator sees what this port answers with, so a call that
        // answered nothing must leave every one of them alone — "other" included.
        assert!(
            snapshot.responses.iter().all(|(_, value)| *value == 0),
            "a dropped call was counted as a response: {:?}",
            snapshot.responses
        );
    }

    /// An application-level event as the client hands it over: a frame with no channel, read by name.
    fn app_event(name: &str, payload: serde_json::Value) -> AppEvent {
        let mut frame = siphon_control_client::proto::EventFrame::new(
            name, "unused", "pbx", "unused", "unused", payload,
        );
        frame.channel = None;
        frame.call_id = None;
        frame.sip_call_id = None;
        AppEvent {
            kind: frame.sip_kind(),
            payload: frame.payload.clone(),
            frame,
        }
    }

    #[test]
    fn a_reconnect_reaches_the_registration_task_and_an_event_does_not_look_like_one() {
        let (dialog_states, _dialogs) = mpsc::unbounded_channel();
        let (updates, mut received) = mpsc::unbounded_channel();
        // The positive control: an event routed on the same channel is not a reconnect.
        route_app_event(
            app_event("SomethingNew", serde_json::json!({})),
            &dialog_states,
            &updates,
        );
        assert!(received.try_recv().is_err());
        route_reconnect(Some("3c1f8a52-6e0d-4b7a-9f21-0d5e8c4b7a10"), &updates);
        assert!(matches!(received.try_recv(), Ok(Update::Reconnected)));
    }

    /// Each class reaches the task that follows it, read from the event names siphon-sip puts on the wire:
    /// a phone's and a trunk's registration change to the registration task, typed, and a dialog state to
    /// the lamps; a class nothing here follows reaches neither.
    #[test]
    fn each_application_event_reaches_the_task_that_follows_its_class() {
        let (dialog_states, mut dialogs) = mpsc::unbounded_channel();
        let (registration_changes, mut changes) = mpsc::unbounded_channel();
        let route = |event| route_app_event(event, &dialog_states, &registration_changes);
        route(app_event(
            "RegistrationChanged",
            serde_json::json!({
                "seq": 4, "instance_epoch": "3c1f8a52-6e0d-4b7a-9f21-0d5e8c4b7a10",
                "aor": "sip:201@office.test", "event": "registered",
                "contacts": [{"uri": "sip:201@192.0.2.20", "expires": 600, "q": 1.0,
                              "received": "sip:192.0.2.20:5061;transport=tls"}],
            }),
        ));
        route(app_event(
            "RegistrantChanged",
            serde_json::json!({
                "seq": 2, "instance_epoch": null, "aor": "sip:office@carrier.example.test",
                "event": "failed", "registrar": "sip:carrier.example.test", "state": "failed",
                "expires_in": 0, "failure_count": 1, "status_code": 403,
            }),
        ));
        route(app_event(
            "DialogStateChanged",
            serde_json::json!({
                "aor": "sip:201@office.test", "state": "confirmed", "direction": "recipient",
                "leg_id": "leg-1", "call_id": "b1@host",
            }),
        ));
        route(app_event("SomethingNew", serde_json::json!({})));

        match changes.try_recv() {
            Ok(Update::Change(Change::Phone(payload))) => {
                assert_eq!(payload.seq, Some(4));
                assert_eq!(
                    payload.contacts[0].received.as_deref(),
                    Some("sip:192.0.2.20:5061;transport=tls")
                );
            }
            other => panic!("the phone's change did not reach the registration task: {other:?}"),
        }
        match changes.try_recv() {
            Ok(Update::Change(Change::Trunk(payload))) => {
                assert_eq!(payload.registration.status_code, Some(403))
            }
            other => panic!("the trunk's change did not reach the registration task: {other:?}"),
        }
        assert!(
            changes.try_recv().is_err(),
            "only the two registration changes"
        );
        let dialog = dialogs
            .try_recv()
            .expect("the dialog state reaches the lamps");
        assert!(dialog.dialog_state().is_some());
        assert!(dialogs.try_recv().is_err(), "only the one dialog state");
    }

    #[test]
    fn retries_back_off_to_a_ceiling_and_start_over_after_a_connection() {
        let mut retry = Retry::default();
        let waits: Vec<u64> = (0..7)
            .map(|_| retry.after(&ControlError::Closed).as_secs())
            .collect();
        assert_eq!(waits, vec![1, 2, 4, 8, 16, 30, 30]);
        retry.reset();
        assert_eq!(retry.after(&ControlError::Closed), FIRST_RETRY);
    }

    #[test]
    fn a_refused_token_waits_a_minute_without_growing_the_backoff() {
        let mut retry = Retry::default();
        assert_eq!(
            retry.after(&ControlError::Unauthorized { status: 401 }),
            REFUSED_TOKEN_RETRY
        );
        assert_eq!(retry.after(&ControlError::Closed), FIRST_RETRY);
    }

    #[test]
    fn every_way_a_call_ends_is_counted_under_its_own_outcome() {
        let cases = [
            (Ending::UnknownNumber, CallOutcome::UnknownNumber),
            (Ending::LookupFailed, CallOutcome::LookupFailed),
            (
                Ending::OrganisationDisabled,
                CallOutcome::OrganisationDisabled,
            ),
            (Ending::AccessRefused, CallOutcome::AccessRefused),
            (Ending::GeoRefused, CallOutcome::GeoRefused),
            (Ending::TrunkAtLimit, CallOutcome::TrunkAtLimit),
            (Ending::EndedBeforeFlow, CallOutcome::EndedBeforeFlow),
            (Ending::ContinuedSession, CallOutcome::ContinuedSession),
            (Ending::Flow(FlowEnding::HungUp), CallOutcome::HungUp),
            (
                Ending::Flow(FlowEnding::CallerHungUp),
                CallOutcome::CallerHungUp,
            ),
            (Ending::Flow(FlowEnding::FlowError), CallOutcome::FlowError),
            (Ending::Flow(FlowEnding::Answered), CallOutcome::Answered),
            (
                Ending::Flow(FlowEnding::VoicemailLeft),
                CallOutcome::VoicemailLeft,
            ),
            (
                Ending::Flow(FlowEnding::NoMessageLeft),
                CallOutcome::NoMessageLeft,
            ),
        ];
        for (ending, outcome) in cases {
            assert_eq!(outcome_of(ending), outcome, "{ending:?}");
        }
    }

    #[test]
    fn the_token_never_shows_in_debug_output() {
        let settings = Settings {
            url: "ws://127.0.0.1:9092/control/ws".to_owned(),
            app: "pbx".to_owned(),
            token: "3f9a0c5e".to_owned(),
        };
        assert!(!format!("{settings:?}").contains("3f9a0c5e"));
    }
}
