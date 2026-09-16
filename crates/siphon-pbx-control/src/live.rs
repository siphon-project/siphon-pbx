//! The one place that talks to the control-plane client: a handed-over call's verbs and events.

use std::sync::Arc;

use siphon_control_client::proto::sip::SipEvent;
use siphon_control_client::{Call, ControlError, ControlErrorCode, PlayOptions, PlaySource};
use siphon_pbx_core::siphon_sip::ANCHOR_PROFILE;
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
    fn answer_anchored(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .answer_anchored(Some(ANCHOR_PROFILE), None)
                .await
                .map_err(verb_error)
        })
    }

    fn play(&self, audio: Arc<[u8]>) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .play(PlaySource::Blob(audio.to_vec()), PlayOptions::default())
                .await
                .map_err(verb_error)
        })
    }

    fn stop(&self) -> VerbFuture<'_> {
        Box::pin(async move { self.call.stop().await.map_err(verb_error) })
    }

    fn hangup(&self) -> VerbFuture<'_> {
        Box::pin(async move { self.call.hangup().await.map_err(verb_error) })
    }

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

/// Forward a call's events to its actor until the call ends: its keypresses, when a prompt finishes
/// (or fails), and the end itself. When the stream closes without an end, dropping the sender tells
/// the actor.
pub async fn pump_events(call: Call, sender: mpsc::Sender<CallInput>) {
    while let Some(event) = call.next_event().await {
        let input = match &event.kind {
            SipEvent::StasisEnd => {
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
            SipEvent::ChannelDtmfReceived => {
                match event.dtmf().and_then(|dtmf| dtmf.digit.chars().next()) {
                    Some(key) => Some(CallInput::Digit { key }),
                    None => {
                        tracing::debug!(channel = call.channel_id(), "a keypress carried no digit");
                        None
                    }
                }
            }
            SipEvent::PlayFinished => match event.play_finished() {
                // The prompt was heard in full: the flow can move on.
                Some(finished) if finished.completed => Some(CallInput::PlaybackFinished),
                // The engine could not play it: the flow must not wait for a finish that never comes.
                Some(finished) if finished.reason == "error" => Some(CallInput::PlaybackFailed {
                    reason: finished.reason,
                }),
                // Stopped or superseded: the flow already moved on, so there is nothing to deliver.
                _ => None,
            },
            other => {
                tracing::debug!(
                    channel = call.channel_id(),
                    event = %other,
                    "an event on a handed-over call needs no action"
                );
                None
            }
        };
        if let Some(input) = input
            && sender.send(input).await.is_err()
        {
            // The actor is done with the call; nothing more to forward.
            return;
        }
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
