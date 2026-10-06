//! What each flow command becomes on the control plane of the connected siphon-sip.
//!
//! siphon-sip 1.9.0 anchors a handed-over call's media on the engine, so a flow can answer, play
//! prompts and collect keypresses; its `dial` verb rings a registered phone while the caller stays
//! unanswered, so a ring becomes a dial to the extensions' addresses-of-record (the actor turns the
//! extension numbers into those, since it knows the organisation). Voicemail plays a beep and records
//! the caller through the media engine. The queue engine still needs a live adapter.

use siphon_pbx_flow::executor::{Command, DivertTo, HangupCause, TimerId, VoiceOption};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, ToggleId, TrunkId, VoiceBotId};
use siphon_pbx_flow::model::{CallerId, DivertReason, ToggleSetting};

/// What the adapter does for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Beep,
    Record {
        mailbox: MailboxId,
        max_secs: u32,
    },
    StopRecording,
    /// Start recording the call itself, each part running at most `max_secs`.
    ///
    /// Distinct from [`Action::Record`] and not a flag on it, although both end in the same control
    /// verb. What the two produce differs in every way that matters afterwards: a voicemail message
    /// belongs to a mailbox, is one file, lights a message-waiting lamp and is deleted by whoever reads
    /// it, while a call recording belongs to the call, arrives in parts, lights nothing and is deleted
    /// by a retention sweep. Folding them into one action with a destination field would put both sets
    /// of consequences behind one `match` arm.
    StartCallRecording {
        max_secs: u32,
    },
    /// Answer the caller with media anchored at the engine.
    Answer,
    /// Play a prompt to the answered caller.
    Play {
        prompt: PromptId,
    },
    /// Stop whatever is playing.
    Stop,
    /// Ring these extensions as B-legs of the unanswered caller for at most `timeout_ms`. The actor
    /// resolves each extension to its address-of-record before dialling.
    Ring {
        targets: Vec<ExtensionId>,
        timeout_ms: u64,
    },
    /// Place the call out through these trunks, in order, ringing for at most `timeout_ms`.
    DialOut {
        trunks: Vec<TrunkId>,
        number: String,
        caller_id: CallerId,
        timeout_ms: u64,
    },
    /// Forward the still-unanswered caller to `target`, carrying the headers that say the call was
    /// diverted, by whom and why. The actor builds those headers: they name the parties as URIs in the
    /// organisation's own SIP domain, and a leg through a trunk names its target at that carrier.
    Divert {
        original_number: String,
        diverting_number: String,
        reason: DivertReason,
        target: DivertTo,
        timeout_ms: u64,
    },
    /// Hand the caller's audio to one of the organisation's voice bots, and tell the bot what it is for.
    ///
    /// **Which bot arrives decided.** The executor resolved it from the block and the organisation's bots
    /// together, so the adapter looks that bot up by id and never chooses: a call whose block could not be
    /// resolved to exactly one bot took the block's unavailable port and produced no action at all.
    ///
    /// `options` travels twice, and that is the design rather than a duplication: the adapter passes it
    /// to the bot so the bot knows what it may report, and the executor checks a report against the
    /// block's own list before routing. One copy is advice to a stranger; the other is the rule.
    StartVoiceBot {
        bot: VoiceBotId,
        instructions: String,
        options: Vec<VoiceOption>,
        timeout_ms: u64,
    },
    /// Let go of the bot's session: the flow has left the block it was serving. The socket stays where it
    /// is; [`Action::DetachVoiceBot`] is the separate decision.
    StopVoiceBot,
    /// Take the caller back from the bot and put it on the media engine's own pipeline.
    DetachVoiceBot,
    /// Put one of the organisation's override toggles in a state.
    ///
    /// The one action here that touches no leg and sends no SIP: it is a write to the organisation's own
    /// storage, and it is an action rather than something the executor does itself because the flow
    /// engine has no I/O. The actor answers it with [`siphon_pbx_flow::executor::Event::OverrideSet`]
    /// carrying what the toggle became.
    SetOverride {
        toggle: ToggleId,
        state: ToggleSetting,
    },
    /// Start copying this call's audio to the organisation's transcriber, and whether its flow asked for
    /// the transcript to be summarised as well.
    ///
    /// `summarise` is carried here and no further than the call's session: it is what the transcriber
    /// reads off its brief, because a summary goes on to a language model and is a second thing to have
    /// agreed to — so it is the flow's decision and never a setting of the transcriber's.
    ///
    /// There is no `StopTranscription`. The copy runs from the step to the end of the call, which is what
    /// `siphon_pbx_flow::model::Transcribe` means by "from here on", and the engine closes the socket when
    /// the call's media goes — so stopping it is not something a flow can ask for and not a verb anything
    /// issues.
    StartTranscription {
        summarise: bool,
    },
    /// End the call: hang up if it was answered, else reject with this final response.
    End {
        unanswered_code: u16,
        unanswered_phrase: &'static str,
    },
    /// Start a local timer; the executor hears about it when it fires.
    StartTimer {
        timer: TimerId,
        after_ms: u64,
    },
    /// Forget a local timer.
    CancelTimer {
        timer: TimerId,
    },
    /// Nothing to do: the command undoes something that never started.
    Nothing,
    /// The PBX adapter cannot carry this out.
    Unsupported {
        reason: &'static str,
    },
}

/// Why a queue cannot be carried out on a live call.
///
/// **A flow with a queue in it can no longer be published** — `IssueCode::QueueIsSimulatorOnly` refuses
/// it where an operator can read why, rather than letting a live caller find out. So the only way to
/// reach this is a version published before that refusal existed: a published version is immutable and a
/// call pins the one it entered on, so a rule added afterwards cannot un-publish it.
///
/// It is reached, so it says what is missing rather than that something is "not wired up". The engine is
/// finished; one verb is not wired. Ringing an agent for a queued caller is a bridging dial and works,
/// but this release does not stop a ring under way, so a caller whose maximum wait ran out — or who
/// pressed the breakout key — would leave an agent's phone ringing and be joined to whoever answered it
/// next. siphon-sip 1.13.0 provides `cancel_dial` for exactly this; mapping `QueueAction::CancelOffer`
/// onto it is what retires this arm. See `siphon_pbx_flow::validate`'s `QUEUE_IS_SIMULATOR_ONLY`.
///
/// The call is resolved rather than left hanging: this becomes a `CommandFailed`, which the executor
/// answers by taking the caller out of the queue and ending the call as a flow error at the queue block,
/// with this reason in its trace.
const NO_QUEUE: &str = "a queue cannot run on a live call in this release: ringing an agent for a queued caller works, but \
     nothing here can stop ringing them when the caller leaves the line first, so that caller would be \
     joined to whoever answered next. This flow was published before that was refused at publish time";

/// The reason phrase for a relayed final response.
///
/// A phrase is decoration — the code is what a caller's phone reads (RFC 3261 §7.2) — but a wrong one
/// misleads whoever reads the trace, so an unfamiliar code gets a neutral phrase rather than a guess.
fn relayed_phrase(code: u16) -> &'static str {
    match code {
        404 => "Not Found",
        408 => "Request Timeout",
        486 => "Busy Here",
        480 => "Temporarily Unavailable",
        503 => "Service Unavailable",
        603 => "Decline",
        _ => "Declined",
    }
}

/// What `command` becomes on the connected siphon-sip.
pub fn translate(command: &Command) -> Action {
    match command {
        Command::Answer => Action::Answer,
        Command::Play { prompt } => Action::Play {
            prompt: prompt.clone(),
        },
        Command::StopPlayback => Action::Stop,
        Command::SetOverride { toggle, state } => Action::SetOverride {
            toggle: toggle.clone(),
            state: *state,
        },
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
        // A refusal carries its own final response. Once the call is answered there is nothing left
        // to refuse with, so the adapter sends a BYE instead, as it does for any other ending.
        Command::Hangup {
            cause: HangupCause::Rejected(cause),
        } => Action::End {
            unanswered_code: cause.status_code(),
            unanswered_phrase: cause.reason_phrase(),
        },
        // The far end's own answer, passed on unchanged: the flow caught nothing, and a carrier's
        // refusal is final, so the caller is better served by what it said than by a code of ours.
        Command::Hangup {
            cause: HangupCause::Relayed { code },
        } => Action::End {
            unanswered_code: *code,
            unanswered_phrase: relayed_phrase(*code),
        },
        Command::StartTimer { timer, after_ms } => Action::StartTimer {
            timer: *timer,
            after_ms: *after_ms,
        },
        Command::CancelTimer { timer } => Action::CancelTimer { timer: *timer },
        Command::PlayTone { .. } => Action::Beep,
        Command::Record { mailbox, max_secs } => Action::Record {
            mailbox: mailbox.clone(),
            max_secs: *max_secs,
        },
        Command::StopRecording => Action::StopRecording,
        Command::Ring {
            targets,
            timeout_ms,
        } => Action::Ring {
            targets: targets.clone(),
            timeout_ms: *timeout_ms,
        },
        Command::StartCallRecording { max_secs } => Action::StartCallRecording {
            max_secs: *max_secs,
        },
        Command::JoinQueue { .. } => Action::Unsupported { reason: NO_QUEUE },
        Command::StartTranscription { summarise } => Action::StartTranscription {
            summarise: *summarise,
        },
        Command::StartVoiceBot {
            bot,
            instructions,
            options,
            timeout_ms,
        } => Action::StartVoiceBot {
            bot: bot.clone(),
            instructions: instructions.clone(),
            options: options.clone(),
            timeout_ms: *timeout_ms,
        },
        Command::StopVoiceBot => Action::StopVoiceBot,
        Command::DetachVoiceBot => Action::DetachVoiceBot,
        Command::DialOut {
            trunks,
            number,
            caller_id,
            timeout_ms,
        } => Action::DialOut {
            trunks: trunks.clone(),
            number: number.clone(),
            caller_id: caller_id.clone(),
            timeout_ms: *timeout_ms,
        },
        Command::Divert {
            original_number,
            diverting_number,
            reason,
            target,
            timeout_ms,
        } => Action::Divert {
            original_number: original_number.clone(),
            diverting_number: diverting_number.clone(),
            reason: *reason,
            target: target.clone(),
            timeout_ms: *timeout_ms,
        },
        Command::CancelRing | Command::LeaveQueue => Action::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::executor::{HangupCause, Tone};
    use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, QueueId};
    use siphon_pbx_flow::model::RejectCause;

    #[test]
    fn voicemail_commands_reach_the_live_recording_adapter() {
        assert_eq!(
            translate(&Command::PlayTone { tone: Tone::Beep }),
            Action::Beep
        );
        assert_eq!(
            translate(&Command::Record {
                mailbox: MailboxId::from("inbox"),
                max_secs: 30
            }),
            Action::Record {
                mailbox: MailboxId::from("inbox"),
                max_secs: 30
            }
        );
        assert_eq!(translate(&Command::StopRecording), Action::StopRecording);
    }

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
    fn a_refused_call_is_answered_with_the_response_its_cause_names() {
        for (cause, code, phrase) in [
            (RejectCause::Busy, 486, "Busy Here"),
            (RejectCause::NotAllowed, 403, "Forbidden"),
            (RejectCause::UnknownNumber, 404, "Not Found"),
        ] {
            assert_eq!(
                translate(&Command::Hangup {
                    cause: HangupCause::Rejected(cause)
                }),
                Action::End {
                    unanswered_code: code,
                    unanswered_phrase: phrase
                },
                "refusing with {cause}"
            );
        }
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
    fn ringing_extensions_becomes_a_dial_carrying_its_timeout() {
        assert_eq!(
            translate(&Command::Ring {
                targets: vec![ExtensionId::from("201"), ExtensionId::from("202")],
                timeout_ms: 20_000,
            }),
            Action::Ring {
                targets: vec![ExtensionId::from("201"), ExtensionId::from("202")],
                timeout_ms: 20_000,
            }
        );
    }

    /// A queue is refused, and the refusal says which half is missing rather than that something is
    /// "not wired up".
    ///
    /// Only a flow published before `IssueCode::QueueIsSimulatorOnly` existed can reach this, so
    /// whoever reads the trace has no publish-time message to go on and this is the whole explanation
    /// they get. Held to naming the ring (which works) and the stopping of it (which does not), because
    /// those are what tell an operator this is a release limit and not their flow.
    ///
    /// **It no longer claims the control plane cannot do it, and that is asserted.** siphon-sip 1.13.0
    /// has `cancel_dial`; the gap is that this release does not send it. A refusal that blames upstream
    /// for a verb upstream ships sends whoever reads it to the wrong repository, so the old wording is
    /// guarded against coming back. The three positive assertions beside it are what keep that negative
    /// from being the only thing holding the message up.
    #[test]
    fn a_queue_is_refused_with_a_reason_that_says_what_is_missing() {
        match translate(&Command::JoinQueue {
            queue: QueueId::from("sales"),
        }) {
            Action::Unsupported { reason } => {
                assert!(reason.contains("queue"), "{reason}");
                assert!(reason.contains("works"), "{reason}");
                assert!(reason.contains("stop ringing"), "{reason}");
                assert!(
                    !reason.contains("control plane"),
                    "the refusal blames the control plane for a verb it has had since 1.13.0: {reason}"
                );
            }
            other => panic!("a queue should be refused, got {other:?}"),
        }
    }

    /// A Transcribe step is carried out, and the step's own summary setting is what reaches the adapter.
    ///
    /// **Both values, because that field is the whole of what this translation carries.** Asserting only
    /// that the command is no longer refused would pass just as well against a translation that dropped
    /// `summarise` — and a dropped `summarise` is a call nobody summarised, which reads as a working
    /// transcription from everywhere except the one setting somebody asked for.
    #[test]
    fn transcribing_is_carried_out_and_carries_the_steps_summary_setting() {
        for summarise in [false, true] {
            assert_eq!(
                translate(&Command::StartTranscription { summarise }),
                Action::StartTranscription { summarise },
                "summarise = {summarise}"
            );
        }
    }

    #[test]
    fn a_divert_is_carried_out_and_never_refused() {
        // Every part of it reaches the adapter: whose call it is decides the headers, and the reason
        // decides what they say. Dropping any one of them would send a divert the far end reads as an
        // ordinary call.
        let command = Command::Divert {
            original_number: "+15550100".to_owned(),
            diverting_number: "201".to_owned(),
            reason: DivertReason::NoAnswer,
            target: DivertTo::Number {
                number: "+15550188".to_owned(),
                trunks: vec![TrunkId::from("carrier")],
                caller_id: CallerId::Caller,
            },
            timeout_ms: 25_000,
        };
        assert_eq!(
            translate(&command),
            Action::Divert {
                original_number: "+15550100".to_owned(),
                diverting_number: "201".to_owned(),
                reason: DivertReason::NoAnswer,
                target: DivertTo::Number {
                    number: "+15550188".to_owned(),
                    trunks: vec![TrunkId::from("carrier")],
                    caller_id: CallerId::Caller,
                },
                timeout_ms: 25_000,
            }
        );
    }

    #[test]
    fn undoing_a_step_that_never_started_does_nothing() {
        for command in [Command::CancelRing, Command::LeaveQueue] {
            assert_eq!(translate(&command), Action::Nothing, "{command:?}");
        }
    }

    #[test]
    fn a_relayed_refusal_answers_with_the_far_ends_own_code() {
        // The flow left the port unconnected, so the caller hears what the carrier said. A carrier
        // 404 reaching the phone as 403 is what this exists to stop.
        assert_eq!(
            translate(&Command::Hangup {
                cause: HangupCause::Relayed { code: 404 }
            }),
            Action::End {
                unanswered_code: 404,
                unanswered_phrase: "Not Found"
            }
        );
    }

    #[test]
    fn a_relayed_code_nobody_has_a_phrase_for_still_goes_out_with_its_code() {
        let Action::End {
            unanswered_code,
            unanswered_phrase,
        } = translate(&Command::Hangup {
            cause: HangupCause::Relayed { code: 484 },
        })
        else {
            panic!("a relayed refusal ends the call");
        };
        assert_eq!(unanswered_code, 484);
        assert_eq!(
            unanswered_phrase, "Declined",
            "neutral rather than a wrong guess"
        );
    }
}
