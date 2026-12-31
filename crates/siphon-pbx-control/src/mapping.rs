//! What each flow command becomes on the control plane of the connected siphon-sip.
//!
//! siphon-sip 1.9.0 anchors a handed-over call's media on the engine, so a flow can answer, play
//! prompts and collect keypresses; its `dial` verb rings a registered phone while the caller stays
//! unanswered, so a ring becomes a dial to the extensions' addresses-of-record (the actor turns the
//! extension numbers into those, since it knows the organisation). Voicemail plays a beep and records
//! the caller through the media engine. A queue is the one block whose state is not the call's own:
//! joining one introduces the caller to a host shared with every other caller in that line, which
//! then asks this call for the hold music, the announcements and the rings — see [`crate::queues`].

use siphon_pbx_flow::executor::{Command, DialPorts, DivertTo, HangupCause, TimerId, VoiceOption};
use siphon_pbx_flow::ids::{
    AnnouncementEndpointId, ExtensionId, FlowId, MailboxId, PromptId, ToggleId,
    TransferDestinationName, TrunkId, VoiceBotId,
};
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
    /// Ask one of the organisation's announcement endpoints for audio for this call, and play what it
    /// answers. The actor reads the endpoint for the call's own organisation, so the endpoint is named
    /// and never an address.
    PlayRemote {
        endpoint: AnnouncementEndpointId,
    },
    /// Load the live version of one of the organisation's flows and hand the call to it. The actor reads
    /// it for the call's own organisation, so the flow is named and a flow of another organisation is one
    /// that does not exist.
    GoToFlow {
        flow: FlowId,
    },
    /// Stop whatever is playing.
    Stop,
    /// Ring these extensions as B-legs of the unanswered caller for at most `timeout_ms`. The actor
    /// resolves each extension to its address-of-record before dialling.
    ///
    /// `beside_the_bot` is a voice bot's cold transfer: the bot stays on the caller while the phones ring,
    /// so the answer is bridged on without a ringback and without the audio being taken back first. Every
    /// other ring is placed with the engine holding the caller, which a bot block before it has already
    /// asked for.
    Ring {
        targets: Vec<ExtensionId>,
        timeout_ms: u64,
        beside_the_bot: bool,
    },
    /// Place the call out through these trunks, in order, ringing for at most `timeout_ms`.
    /// `beside_the_bot` as for [`Action::Ring`].
    DialOut {
        trunks: Vec<TrunkId>,
        number: String,
        caller_id: CallerId,
        timeout_ms: u64,
        beside_the_bot: bool,
    },
    /// Place the call to a WhatsApp user, from one of the organisation's business numbers.
    DialWhatsApp {
        business_number: String,
        number: String,
        timeout_ms: u64,
    },
    /// Send a REFER on the caller's own leg, asking its side to call `to` itself.
    Refer {
        to: String,
    },
    /// Loop the organisation's hold prompt to the caller while the bot consults: `play {repeat: "inf"}`,
    /// stopped by [`Action::Stop`]. Never the `hold` verb.
    PlayOnHold {
        prompt: PromptId,
    },
    /// Loop a ringback preset to the caller while the bot consults, for an organisation with no hold
    /// prompt: `play {tone, repeat: "inf"}`, stopped by [`Action::Stop`].
    PlayToneOnHold {
        tone: String,
    },
    /// Place a warm transfer's consult on a leg of its own, answered by the caller's bot on a consult
    /// session of its own. See [`crate::consult`].
    PlaceConsult {
        target: siphon_pbx_flow::executor::ConsultTarget,
        summary: String,
        timeout_ms: u64,
    },
    /// Join the caller to the consult's destination: the consult's bot lets go, and the two are bridged.
    ConnectConsult,
    /// Hang the consult's leg up and close its session.
    HangUpConsult,
    /// Give the caller back to its bot, on the session it already has. `resumed` is why, for the bot's `start`
    /// frame.
    ReattachVoiceBot {
        resumed: Option<siphon_pbx_flow::executor::Resumed>,
    },
    /// Answer the voice bot's transfer request. Touches no leg: the bot is holding a request open for it.
    AnswerTransfer {
        verdict: siphon_pbx_flow::executor::TransferVerdict,
        reason: Option<String>,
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
        /// Which of the organisation's transfer destinations the bot is told about; `None` for every one.
        destinations: Option<Vec<TransferDestinationName>>,
        timeout_ms: u64,
        /// Whether an earlier Prepare bot block already told this bot about the call, so its session (and
        /// the instance it named) is taken over rather than a second one opened.
        prepared: bool,
    },
    /// Let go of the bot's session: the flow has left the block it was serving. The socket stays where it
    /// is; [`Action::DetachVoiceBot`] is the separate decision.
    StopVoiceBot,
    /// Take the caller back from the bot and put it on the media engine's own pipeline.
    DetachVoiceBot,
    /// Tell one of the organisation's bots about the call so it can get ready, ringing the caller
    /// meanwhile when `ring` says it is still unanswered.
    PrepareVoiceBot {
        bot: VoiceBotId,
        ring: bool,
        /// How long the block waits, told to the bot.
        max_wait_secs: u16,
        /// Which dial ports the flow connected.
        dial: DialPorts,
    },
    /// Pick one bot of a block's pool for this call and hold a place on it, answered by
    /// [`siphon_pbx_flow::executor::Event::PoolBotChosen`] or `PoolBotUnavailable`. Which bot is read from
    /// the pools' counters in Postgres, across every node, by the one rule the simulator applies too.
    ChoosePoolBot {
        pool: siphon_pbx_flow::model::BotPool,
        excluded: Vec<VoiceBotId>,
    },
    /// Let go of a bot that was prepared and is not coming to be used.
    ReleasePreparedVoiceBot,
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
    /// Change how the extension that placed this call is handled.
    ///
    /// Like [`Self::SetOverride`] a write to the organisation's own storage with no leg and no SIP, but
    /// aimed at **the calling extension only**: the actor passes the one its registration check named, so
    /// nothing a flow or a dialled string says can aim it at another. The actor answers with
    /// [`siphon_pbx_flow::executor::Event::CallHandlingChanged`].
    ChangeCallHandling {
        change: siphon_pbx_flow::model::CallHandlingChange,
    },
    /// Take over a call ringing elsewhere in the organisation, and join this caller to it.
    ///
    /// **Reaches a different call, which no other action here does.** Every other action is about the
    /// leg the adapter is holding; this one finds a *second* call through the registry of ringing calls
    /// and asks that call's own actor to be taken over. The verbs are issued there, by the only thing
    /// that owns that call's state. See [`crate::ringing`] and [`crate::pickup`].
    PickUpACall {
        from: siphon_pbx_flow::model::PickUpFrom,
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
    /// A Listen step ran: open a session that names the call to the listener (one of the organisation's
    /// bots) and ask the media engine for a copy of the call's audio, shaped as the step says. Like a
    /// transcript's copy there is no stop: it runs to the end of the call, pausing under a voice bot.
    StartListening {
        bot: VoiceBotId,
        direction: siphon_pbx_flow::model::ListenDirection,
        channels: siphon_pbx_flow::model::ListenChannels,
        sample_rate: u32,
    },
    /// A Translate step ran: record that the call is to be translated once it connects, and open the session
    /// that names it to the organisation's translator. The split itself starts at the bridge. Both languages
    /// travel with the action because the brief the translator reads is built from them.
    StartTranslation {
        caller_language: siphon_pbx_flow::ids::LanguageTag,
        callee_language: siphon_pbx_flow::model::CalleeLanguage,
    },
    /// End the call: hang up if it was answered, else reject with this final response.
    End {
        unanswered_code: u16,
        unanswered_phrase: &'static str,
    },
    /// Put the answered caller in one of the organisation's queues.
    ///
    /// The queue itself is **not** this call's: it is shared by every caller waiting in it and every
    /// agent staffing it, so it lives beside the calls rather than inside one (see [`crate::queues`]).
    /// What this action does is introduce the caller to it and hand over the caller's own mailbox; from
    /// then on the queue asks this call for things — hold music, an announcement, a ring, a ring
    /// stopped — and the call reports back what became of them.
    JoinQueue {
        queue: siphon_pbx_flow::ids::QueueId,
    },
    /// Take the caller out of the queue they are waiting in: they hung up, or pressed the breakout key.
    ///
    /// **Carried out before the rest of the batch, and that ordering is the whole of why it is an action
    /// rather than bookkeeping.** The executor pushes this and then the commands of whatever the caller
    /// is going to instead, in one batch; stopping the agents' phones has to happen before those run, or
    /// an agent answering a moment later is bridged onto a caller who is already in a voicemail
    /// recording.
    LeaveQueue,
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
    ///
    /// **Nothing in this release produces one.** It was last reached by a queue, and a queue runs on a
    /// live call now, so every flow command maps to something that really happens. The variant stays
    /// because it is the one honest answer to "the connected siphon-sip cannot do this": it becomes a
    /// `CommandFailed`, which ends the call as a flow error at that block with this reason in its trace
    /// and counts the command on `siphon_pbx_flow_steps_unsupported_total` — rather than answering the
    /// caller as though the step had worked.
    Unsupported {
        reason: &'static str,
    },
}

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
        Command::PlayRemote { endpoint } => Action::PlayRemote {
            endpoint: endpoint.clone(),
        },
        Command::GoToFlow { flow } => Action::GoToFlow { flow: flow.clone() },
        Command::StopPlayback => Action::Stop,
        Command::SetOverride { toggle, state } => Action::SetOverride {
            toggle: toggle.clone(),
            state: *state,
        },
        Command::ChangeCallHandling { change } => Action::ChangeCallHandling {
            change: change.clone(),
        },
        Command::PickUpACall { from } => Action::PickUpACall { from: from.clone() },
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
        // An anonymous caller to an extension that rejects them (TS 24.611): 433 Anonymity Disallowed, RFC 5079.
        // A 4xx, so an upstream trunk may still try elsewhere. Past the answer there is nothing to refuse with
        // and the adapter sends a BYE, as for any other ending.
        Command::Hangup {
            cause: HangupCause::AnonymityDisallowed,
        } => Action::End {
            unanswered_code: 433,
            unanswered_phrase: "Anonymity Disallowed",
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
            beside_the_bot: false,
        },
        Command::RingBesideTheBot {
            targets,
            timeout_ms,
        } => Action::Ring {
            targets: targets.clone(),
            timeout_ms: *timeout_ms,
            beside_the_bot: true,
        },
        Command::DialOutBesideTheBot {
            trunks,
            number,
            caller_id,
            timeout_ms,
        } => Action::DialOut {
            trunks: trunks.clone(),
            number: number.clone(),
            caller_id: caller_id.clone(),
            timeout_ms: *timeout_ms,
            beside_the_bot: true,
        },
        Command::Refer { to } => Action::Refer { to: to.clone() },
        Command::PlayOnHold { prompt } => Action::PlayOnHold {
            prompt: prompt.clone(),
        },
        Command::PlayToneOnHold { tone } => Action::PlayToneOnHold { tone: tone.clone() },
        Command::PlaceConsult {
            target,
            summary,
            timeout_ms,
        } => Action::PlaceConsult {
            target: target.clone(),
            summary: summary.clone(),
            timeout_ms: *timeout_ms,
        },
        Command::ConnectConsult => Action::ConnectConsult,
        Command::HangUpConsult => Action::HangUpConsult,
        Command::ReattachVoiceBot { resumed } => Action::ReattachVoiceBot { resumed: *resumed },
        Command::AnswerTransfer { verdict, reason } => Action::AnswerTransfer {
            verdict: *verdict,
            reason: reason.clone(),
        },
        Command::StartCallRecording { max_secs } => Action::StartCallRecording {
            max_secs: *max_secs,
        },
        Command::JoinQueue { queue } => Action::JoinQueue {
            queue: queue.clone(),
        },
        Command::LeaveQueue => Action::LeaveQueue,
        Command::StartTranscription { summarise } => Action::StartTranscription {
            summarise: *summarise,
        },
        Command::StartListening {
            bot,
            direction,
            channels,
            sample_rate,
        } => Action::StartListening {
            bot: bot.clone(),
            direction: *direction,
            channels: *channels,
            sample_rate: *sample_rate,
        },
        Command::StartTranslation {
            caller_language,
            callee_language,
        } => Action::StartTranslation {
            caller_language: caller_language.clone(),
            callee_language: callee_language.clone(),
        },
        Command::StartVoiceBot {
            bot,
            instructions,
            options,
            destinations,
            timeout_ms,
            prepared,
        } => Action::StartVoiceBot {
            bot: bot.clone(),
            instructions: instructions.clone(),
            options: options.clone(),
            destinations: destinations.clone(),
            timeout_ms: *timeout_ms,
            prepared: *prepared,
        },
        Command::PrepareVoiceBot {
            bot,
            ring,
            max_wait_secs,
            dial,
        } => Action::PrepareVoiceBot {
            bot: bot.clone(),
            ring: *ring,
            max_wait_secs: *max_wait_secs,
            dial: *dial,
        },
        Command::ChoosePoolBot { pool, excluded } => Action::ChoosePoolBot {
            pool: pool.clone(),
            excluded: excluded.clone(),
        },
        Command::ReleasePreparedVoiceBot => Action::ReleasePreparedVoiceBot,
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
            beside_the_bot: false,
        },
        Command::DialWhatsApp {
            business_number,
            number,
            timeout_ms,
        } => Action::DialWhatsApp {
            business_number: business_number.clone(),
            number: number.clone(),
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
        Command::CancelRing => Action::Nothing,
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
    fn a_hand_over_names_its_flow() {
        assert_eq!(
            translate(&Command::GoToFlow {
                flow: FlowId::from("department")
            }),
            Action::GoToFlow {
                flow: FlowId::from("department")
            }
        );
    }

    #[test]
    fn a_remote_announcement_names_its_endpoint_and_never_an_address() {
        assert_eq!(
            translate(&Command::PlayRemote {
                endpoint: AnnouncementEndpointId::from("weather")
            }),
            Action::PlayRemote {
                endpoint: AnnouncementEndpointId::from("weather")
            }
        );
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
    fn an_anonymous_caller_refused_by_an_extension_is_answered_433_and_a_hang_up_is_not() {
        assert_eq!(
            translate(&Command::Hangup {
                cause: HangupCause::AnonymityDisallowed
            }),
            Action::End {
                unanswered_code: 433,
                unanswered_phrase: "Anonymity Disallowed"
            }
        );
        // The control: a plain hang-up stays 480.
        assert_ne!(
            translate(&Command::Hangup {
                cause: HangupCause::Normal
            }),
            translate(&Command::Hangup {
                cause: HangupCause::AnonymityDisallowed
            })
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
    fn ringing_extensions_becomes_a_dial_carrying_its_timeout() {
        assert_eq!(
            translate(&Command::Ring {
                targets: vec![ExtensionId::from("201"), ExtensionId::from("202")],
                timeout_ms: 20_000,
            }),
            Action::Ring {
                targets: vec![ExtensionId::from("201"), ExtensionId::from("202")],
                timeout_ms: 20_000,
                beside_the_bot: false,
            }
        );
    }

    /// A bot's cold transfer rings and dials out **beside the bot**, and only it does: an ordinary ring or
    /// call out is placed with the engine holding the caller. The flag is what tells the actor to bridge the
    /// answer on without taking the audio back first, so a transfer that lost it would ring with the caller
    /// in silence and an ordinary ring that gained it would skip a hand-back.
    #[test]
    fn a_bots_transfer_rings_and_dials_out_beside_the_bot_and_nothing_else_does() {
        let targets = vec![ExtensionId::from("201")];
        assert!(matches!(
            translate(&Command::RingBesideTheBot {
                targets: targets.clone(),
                timeout_ms: 30_000,
            }),
            Action::Ring { beside_the_bot: true, ref targets, timeout_ms: 30_000 }
                if targets == &[ExtensionId::from("201")]
        ));
        assert!(matches!(
            translate(&Command::Ring {
                targets,
                timeout_ms: 30_000,
            }),
            Action::Ring {
                beside_the_bot: false,
                ..
            }
        ));
        let out = |beside: bool| {
            let (trunks, number, caller_id, timeout_ms) = (
                vec![TrunkId::from("main")],
                "+15550199".to_owned(),
                CallerId::Trunk,
                30_000,
            );
            translate(&if beside {
                Command::DialOutBesideTheBot {
                    trunks,
                    number,
                    caller_id,
                    timeout_ms,
                }
            } else {
                Command::DialOut {
                    trunks,
                    number,
                    caller_id,
                    timeout_ms,
                }
            })
        };
        assert!(matches!(
            out(true),
            Action::DialOut {
                beside_the_bot: true,
                ..
            }
        ));
        assert!(matches!(
            out(false),
            Action::DialOut {
                beside_the_bot: false,
                ..
            }
        ));
        assert_eq!(
            translate(&Command::Refer {
                to: "sip:+15550199@office.test".to_owned()
            }),
            Action::Refer {
                to: "sip:+15550199@office.test".to_owned()
            }
        );
    }

    /// A queue is carried out, naming the queue the caller joins, and leaving it is carried out too.
    ///
    /// **Both halves, because neither is any use alone.** Joining without leaving is a caller nothing
    /// ever takes out of the line — the queue goes on ringing agents for somebody who hung up — and
    /// leaving without joining is nothing at all. `Action::Nothing` is asserted *against* for both,
    /// because that is what `LeaveQueue` used to be and what a queue would silently become again if
    /// either arm were dropped: no refusal, no error, and a caller the queue never hears about.
    #[test]
    fn joining_a_queue_and_leaving_it_are_both_carried_out() {
        assert_eq!(
            translate(&Command::JoinQueue {
                queue: QueueId::from("sales"),
            }),
            Action::JoinQueue {
                queue: QueueId::from("sales"),
            },
            "the queue the caller joins is what the adapter needs; a join that named none would put \
             every caller in the same line"
        );
        assert_eq!(translate(&Command::LeaveQueue), Action::LeaveQueue);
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

    /// A Listen step reaches the adapter as its own action carrying every one of its settings. Asserted on
    /// all four, because a dropped `direction` is a listener hearing a party the author left out, and a
    /// dropped `sample_rate` is a stream at a rate the listener was never told to expect.
    #[test]
    fn listening_is_carried_out_and_carries_every_setting_of_the_step() {
        use siphon_pbx_flow::model::{ListenChannels, ListenDirection};
        let command = Command::StartListening {
            bot: VoiceBotId::from("listener"),
            direction: ListenDirection::Callee,
            channels: ListenChannels::Mono,
            sample_rate: 24_000,
        };
        assert_eq!(
            translate(&command),
            Action::StartListening {
                bot: VoiceBotId::from("listener"),
                direction: ListenDirection::Callee,
                channels: ListenChannels::Mono,
                sample_rate: 24_000,
            }
        );
        assert_ne!(translate(&command), Action::Nothing);
    }

    /// A Translate step reaches the adapter as its own action carrying both languages, which are what the
    /// translator's brief is built from. It is asserted not to be `Nothing` or `Unsupported`: the first would
    /// swallow the step silently and the second would end the call, where the step's contract is its
    /// `failed` port.
    #[test]
    fn translating_maps_to_its_own_action_and_is_neither_swallowed_nor_a_call_ender() {
        let action = translate(&Command::StartTranslation {
            caller_language: "en".parse().expect("language"),
            callee_language: siphon_pbx_flow::model::CalleeLanguage::Fixed {
                language: "nl".parse().expect("language"),
            },
        });
        assert_eq!(
            action,
            Action::StartTranslation {
                caller_language: "en".parse().expect("language"),
                callee_language: siphon_pbx_flow::model::CalleeLanguage::Fixed {
                    language: "nl".parse().expect("language"),
                },
            }
        );
        assert_ne!(action, Action::Nothing);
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
    fn preparing_and_releasing_a_voice_bot_are_their_own_actions() {
        assert_eq!(
            translate(&Command::PrepareVoiceBot {
                bot: VoiceBotId::from("assistant"),
                ring: true,
                max_wait_secs: 10,
                dial: DialPorts {
                    dial: true,
                    dial_record: false,
                },
            }),
            Action::PrepareVoiceBot {
                bot: VoiceBotId::from("assistant"),
                ring: true,
                max_wait_secs: 10,
                dial: DialPorts {
                    dial: true,
                    dial_record: false,
                },
            }
        );
        assert_eq!(
            translate(&Command::ReleasePreparedVoiceBot),
            Action::ReleasePreparedVoiceBot
        );
    }

    #[test]
    fn undoing_a_ring_that_never_started_does_nothing() {
        assert_eq!(translate(&Command::CancelRing), Action::Nothing);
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
