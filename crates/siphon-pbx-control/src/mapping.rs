//! What each flow command becomes on the control plane of the connected siphon-sip.
//!
//! siphon-sip 1.9.0 anchors a handed-over call's media on the engine, so a flow can answer, play
//! prompts and collect keypresses. It still has no verb to ring a phone while the caller stays
//! unanswered, and no recording verb, so those steps are refused here with the reason and the call
//! ends as a flow error rather than getting a 200 with nothing behind it.

use siphon_pbx_flow::executor::{Command, HangupCause, TimerId};
use siphon_pbx_flow::ids::PromptId;

/// What the adapter does for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Answer the caller with media anchored at the engine.
    Answer,
    /// Play a prompt to the answered caller.
    Play { prompt: PromptId },
    /// Stop whatever is playing.
    Stop,
    /// End the call: hang up if it was answered, else reject with this final response.
    End {
        unanswered_code: u16,
        unanswered_phrase: &'static str,
    },
    /// Start a local timer; the executor hears about it when it fires.
    StartTimer { timer: TimerId, after_ms: u64 },
    /// Forget a local timer.
    CancelTimer { timer: TimerId },
    /// Nothing to do: the command undoes something that never started.
    Nothing,
    /// The connected siphon-sip cannot carry this out.
    Unsupported { reason: &'static str },
}

const NO_RINGING: &str =
    "the connected siphon-sip has no verb to ring a phone while the caller stays unanswered";
const NO_RECORDING: &str =
    "the connected siphon-sip has no verb to record a call, so voicemail is not available";
const NO_QUEUE: &str = "a queue rings agents to connect the caller, which needs the ring verb the connected siphon-sip does not offer for a handed-over call";

/// What `command` becomes on the connected siphon-sip.
pub fn translate(command: &Command) -> Action {
    match command {
        Command::Answer => Action::Answer,
        Command::Play { prompt } => Action::Play {
            prompt: prompt.clone(),
        },
        Command::StopPlayback => Action::Stop,
        // Ending a call is a BYE once it is answered and a final response before that; the adapter,
        // which knows whether the call was answered, decides. 480 rather than a 6xx before answer: a
        // 6xx is global and would stop an upstream trunk trying elsewhere (RFC 3261 §21.6).
        Command::Hangup {
            cause: HangupCause::Normal,
        } => Action::End {
            unanswered_code: 480,
            unanswered_phrase: "Temporarily Unavailable",
        },
        // 500 rather than 503: siphon-sip already answers 503 when no controller is connected, so
        // the two stay distinguishable in a trace or a CDR.
        Command::Hangup {
            cause: HangupCause::FlowError,
        } => Action::End {
            unanswered_code: 500,
            unanswered_phrase: "Server Internal Error",
        },
        Command::StartTimer { timer, after_ms } => Action::StartTimer {
            timer: *timer,
            after_ms: *after_ms,
        },
        Command::CancelTimer { timer } => Action::CancelTimer { timer: *timer },
        // The beep only precedes a voicemail recording, which the connected siphon-sip cannot take.
        Command::PlayTone { .. } | Command::Record { .. } => Action::Unsupported {
            reason: NO_RECORDING,
        },
        Command::Ring { .. } => Action::Unsupported { reason: NO_RINGING },
        Command::JoinQueue { .. } => Action::Unsupported { reason: NO_QUEUE },
        Command::CancelRing | Command::StopRecording | Command::LeaveQueue => Action::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::executor::{HangupCause, Tone};
    use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, QueueId};

    #[test]
    fn answering_playing_and_stopping_are_carried_out() {
        assert_eq!(translate(&Command::Answer), Action::Answer);
        assert_eq!(
            translate(&Command::Play {
                prompt: PromptId::from("welcome")
            }),
            Action::Play {
                prompt: PromptId::from("welcome")
            }
        );
        assert_eq!(translate(&Command::StopPlayback), Action::Stop);
    }

    #[test]
    fn a_flow_that_hangs_up_ends_the_call_with_480_before_answer() {
        assert_eq!(
            translate(&Command::Hangup {
                cause: HangupCause::Normal
            }),
            Action::End {
                unanswered_code: 480,
                unanswered_phrase: "Temporarily Unavailable"
            }
        );
    }

    #[test]
    fn a_flow_error_ends_the_call_with_500_before_answer() {
        assert_eq!(
            translate(&Command::Hangup {
                cause: HangupCause::FlowError
            }),
            Action::End {
                unanswered_code: 500,
                unanswered_phrase: "Server Internal Error"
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
    fn a_ringing_phone_a_recording_or_a_queue_is_refused_with_its_reason() {
        let cases = [
            (Command::PlayTone { tone: Tone::Beep }, "voicemail"),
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
            Command::CancelRing,
            Command::StopRecording,
            Command::LeaveQueue,
        ] {
            assert_eq!(translate(&command), Action::Nothing, "{command:?}");
        }
    }
}
