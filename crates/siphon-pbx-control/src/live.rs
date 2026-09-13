//! The one place that talks to the control-plane client: a handed-over call's verbs and events.

use siphon_control_client::proto::sip::SipEvent;
use siphon_control_client::{Call, ControlError, ControlErrorCode};
use tokio::sync::mpsc;

use crate::actor::CallInput;
use crate::control::{CallControl, VerbError, VerbFuture};

/// A handed-over call on the control plane.
pub struct LiveCall {
    call: Call,
}

impl LiveCall {
    pub fn new(call: Call) -> Self {
        Self { call }
    }
}

impl CallControl for LiveCall {
    fn reject(&self, code: u16, phrase: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .reject(code, Some(phrase))
                .await
                .map_err(verb_error)
        })
    }
}

/// What a control-plane error means for the call.
fn verb_error(error: ControlError) -> VerbError {
    match error {
        ControlError::Command {
            code: ControlErrorCode::NotFound,
            ..
        } => VerbError::Gone,
        ControlError::Command { code, message } => VerbError::Refused {
            code: format!("{code:?}"),
            message,
        },
        other => VerbError::Connection(other.to_string()),
    }
}

/// Forward a call's events to its actor until the call ends. Only the end matters to a call on the
/// connected siphon-sip: without anchored media there are no digits or playback events to act on.
/// When the stream closes without an end, dropping the sender tells the actor.
pub async fn pump_events(call: Call, sender: mpsc::Sender<CallInput>) {
    while let Some(event) = call.next_event().await {
        if event.kind == SipEvent::StasisEnd {
            let reason = event
                .payload
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned();
            // The actor may already be done with the call; then nobody needs to hear this.
            let _ = sender.send(CallInput::Ended { reason }).await;
            return;
        }
        tracing::debug!(
            channel = call.channel_id(),
            event = %event.kind,
            "an event on a handed-over call needs no action"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_that_no_longer_exists_is_gone_not_a_failure() {
        assert_eq!(
            verb_error(ControlError::Command {
                code: ControlErrorCode::NotFound,
                message: "no such channel".to_owned(),
            }),
            VerbError::Gone
        );
    }

    #[test]
    fn a_refusal_keeps_its_code_and_message() {
        assert_eq!(
            verb_error(ControlError::Command {
                code: ControlErrorCode::InvalidState,
                message: "already answered".to_owned(),
            }),
            VerbError::Refused {
                code: "InvalidState".to_owned(),
                message: "already answered".to_owned(),
            }
        );
    }

    #[test]
    fn a_transport_failure_is_a_connection_failure() {
        assert!(matches!(
            verb_error(ControlError::Closed),
            VerbError::Connection(_)
        ));
        assert!(matches!(
            verb_error(ControlError::Timeout(std::time::Duration::from_secs(10))),
            VerbError::Connection(_)
        ));
    }
}
