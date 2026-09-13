//! What each flow command becomes on the control plane of the connected siphon-sip.
//!
//! siphon-sip 1.8.7 hands a call over held unanswered, and offers no way to anchor its media on the
//! engine except into a WebSocket bridge, no verb to ring a phone while the caller stays unanswered,
//! and no recording verb. So a flow can route (schedules, overrides, variables) and end a call, and
//! every step that needs audio or a ringing phone is refused here with the reason. The caller never
//! gets a 200 with nothing behind it: an unsupported step ends the call as a flow error.

use siphon_pbx_flow::executor::{Command, HangupCause, TimerId};

/// What the adapter does for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// End the unanswered call with this final response.
    Reject { code: u16, phrase: &'static str },
    /// Start a local timer; the executor hears about it when it fires.
    StartTimer { timer: TimerId, after_ms: u64 },
    /// Forget a local timer.
    CancelTimer { timer: TimerId },
    /// Nothing to do: the command undoes something that never started.
    Nothing,
    /// The connected siphon-sip cannot carry this out.
    Unsupported { reason: &'static str },
}

const NO_ANCHORED_MEDIA: &str = "the connected siphon-sip cannot answer a handed-over call with media on the engine except into a WebSocket bridge";
const NO_RINGING: &str =
    "the connected siphon-sip has no verb to ring a phone while the caller stays unanswered";
const NO_RECORDING: &str = "the connected siphon-sip has no verb to record a call";
const NO_QUEUE: &str = "a queue answers the caller and rings agents, and the connected siphon-sip can do neither for a handed-over call";

/// What `command` becomes on the connected siphon-sip.
pub fn translate(command: &Command) -> Action {
    match command {
        // A handed-over call is never answered on this siphon-sip (see `NO_ANCHORED_MEDIA`), so
        // ending it is always a final response, never a BYE. 480 rather than a 6xx: a 6xx is
        // global and would stop an upstream trunk trying elsewhere (RFC 3261 §21.6).
        Command::Hangup {
            cause: HangupCause::Normal,
        } => Action::Reject {
            code: 480,
            phrase: "Temporarily Unavailable",
        },
        // 500 rather than 503: siphon-sip already answers 503 when no controller is connected, so
        // the two stay distinguishable in a trace or a CDR.
        Command::Hangup {
            cause: HangupCause::FlowError,
        } => Action::Reject {
            code: 500,
            phrase: "Server Internal Error",
        },
        Command::StartTimer { timer, after_ms } => Action::StartTimer {
            timer: *timer,
            after_ms: *after_ms,
        },
        Command::CancelTimer { timer } => Action::CancelTimer { timer: *timer },
        Command::Answer | Command::Play { .. } | Command::PlayTone { .. } => Action::Unsupported {
            reason: NO_ANCHORED_MEDIA,
        },
        Command::Ring { .. } => Action::Unsupported { reason: NO_RINGING },
        Command::Record { .. } => Action::Unsupported {
            reason: NO_RECORDING,
        },
        Command::JoinQueue { .. } => Action::Unsupported { reason: NO_QUEUE },
        Command::StopPlayback
        | Command::CancelRing
        | Command::StopRecording
        | Command::LeaveQueue => Action::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::executor::{HangupCause, Tone};
    use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, QueueId};

    #[test]
    fn a_flow_that_hangs_up_before_answering_ends_the_call_with_480() {
        assert_eq!(
            translate(&Command::Hangup {
                cause: HangupCause::Normal
            }),
            Action::Reject {
                code: 480,
                phrase: "Temporarily Unavailable"
            }
        );
    }

    #[test]
    fn a_flow_error_ends_the_call_with_500() {
        assert_eq!(
            translate(&Command::Hangup {
                cause: HangupCause::FlowError
            }),
            Action::Reject {
                code: 500,
                phrase: "Server Internal Error"
            }
        );
    }

    #[test]
    fn timers_are_kept_by_the_adapter() {
        assert_eq!(
            translate(&Command::StartTimer {
                timer: TimerId(7),
                after_ms: 5_000
            }),
            Action::StartTimer {
                timer: TimerId(7),
                after_ms: 5_000
            }
        );
        assert_eq!(
            translate(&Command::CancelTimer { timer: TimerId(7) }),
            Action::CancelTimer { timer: TimerId(7) }
        );
    }

    #[test]
    fn every_step_that_needs_media_a_ringing_phone_or_a_recording_is_refused_with_its_reason() {
        let cases = [
            (Command::Answer, "media"),
            (
                Command::Play {
                    prompt: PromptId::from("welcome"),
                },
                "media",
            ),
            (Command::PlayTone { tone: Tone::Beep }, "media"),
            (
                Command::Ring {
                    targets: vec![ExtensionId::from("201")],
                },
                "ring",
            ),
            (
                Command::Record {
                    mailbox: MailboxId::from("general"),
                    max_secs: 120,
                },
                "record",
            ),
            (
                Command::JoinQueue {
                    queue: QueueId::from("sales"),
                },
                "queue",
            ),
        ];
        for (command, mentions) in cases {
            match translate(&command) {
                Action::Unsupported { reason } => {
                    assert!(reason.contains(mentions), "{command:?}: {reason}");
                }
                other => panic!("{command:?} should be refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn undoing_a_step_that_never_started_does_nothing() {
        for command in [
            Command::StopPlayback,
            Command::CancelRing,
            Command::StopRecording,
            Command::LeaveQueue,
        ] {
            assert_eq!(translate(&command), Action::Nothing, "{command:?}");
        }
    }
}
