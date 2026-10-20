//! The control-plane connection, and the calls it hands over.
//!
//! One supervisor per process keeps the connection to siphon-sip's control plane up, turns each
//! handed-over call into an actor task, and counts what becomes of it. A refused token or an
//! unreachable siphon-sip never stops the process: the API and the UI keep working, and the
//! supervisor keeps trying.

use std::sync::Arc;
use std::time::Duration;

use siphon_control_client::{AppEventStream, Call, ClientConfig, ControlError, SipClient};
use siphon_pbx_core::live_calls::{CallOutcome, LiveCalls};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::actor::{self, CallSummary, Ending, FlowEnding, Handover, MAILBOX_DEPTH, Services};
use crate::control::CallControl;
use crate::incoming;
use crate::live::{LiveCall, pump_events};
use crate::originate::{ControlSlot, Originator, Reattachments};
use crate::presence::Presence;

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

/// Keep the control plane connected and run every handed-over call, until `shutdown` turns true.
pub async fn supervise(
    settings: Settings,
    services: Services,
    live: Arc<LiveCalls>,
    placing: Placing,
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
        // on its own stream rather than the call handler's: taking the generic event sink would replace
        // the facade's own router and silently stop every call.
        //
        // Pumped in a task of its own, aborted with the connection like the probe, because handling one
        // is an HTTP push to siphon-sip and must not sit in the loop that accepts calls.
        let lamps = tokio::spawn(watch_dialog_state(
            client.app_events(),
            services.presence.clone(),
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
async fn watch_dialog_state(mut events: AppEventStream, presence: Presence) {
    if !presence.serves_lamps() {
        // Nothing can be pushed, so nothing is worth draining for. The subscriptions that would have
        // been told cannot be accepted on this deployment either.
        return;
    }
    while let Some(event) = events.next().await {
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
    let control = LiveCall::new(call.clone());
    if call.is_reattached() {
        tracing::error!(%sip_call_id, "siphon-pbx reconnected and no longer has this call's flow state; rejecting it 500");
        let _ = refuse(&control, &sip_call_id).await;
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

async fn refuse(control: &dyn CallControl, sip_call_id: &str) -> Result<(), ()> {
    control
        .reject(500, "Server Internal Error")
        .await
        .map_err(|error| {
            tracing::warn!(%sip_call_id, %error, "the rejection did not go through");
        })
}

fn count(live: &LiveCalls, summary: &CallSummary) {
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
        Ending::EndedBeforeFlow => CallOutcome::EndedBeforeFlow,
        Ending::ContinuedSession => CallOutcome::ContinuedSession,
        Ending::Flow(FlowEnding::HungUp) => CallOutcome::HungUp,
        Ending::Flow(FlowEnding::CallerHungUp) => CallOutcome::CallerHungUp,
        Ending::Flow(FlowEnding::FlowError) => CallOutcome::FlowError,
        Ending::Flow(FlowEnding::Answered) => CallOutcome::Answered,
        Ending::Flow(FlowEnding::VoicemailLeft) => CallOutcome::VoicemailLeft,
        Ending::Flow(FlowEnding::NoMessageLeft) => CallOutcome::NoMessageLeft,
        Ending::Flow(FlowEnding::Rejected) => CallOutcome::Rejected,
        Ending::Flow(FlowEnding::DialledOut) => CallOutcome::DialledOut,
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
