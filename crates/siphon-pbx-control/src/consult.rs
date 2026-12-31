//! A voice bot's warm transfer, on the consult's own leg: the second call the caller's actor places while the
//! caller waits on hold, answered by the same bot on a consult session of its own.
//!
//! **The consult is one person being asked one question.** The bot that called them says who is calling and
//! why (the summary the caller's bot sent with its transfer request), and reports [`VoiceReport::Accept`] or
//! [`VoiceReport::Decline`]. Everything else that can happen to the leg — nobody answers, it is busy, the
//! destination hangs up, the bot goes away without saying — is a transfer that did not go through, and the
//! caller goes back to their own bot. Nothing here decides that: it reads what the leg and the session say
//! and carries it into the caller's mailbox, and the flow's executor, which holds the consult's deadline,
//! decides what the call does.
//!
//! **Both legs are this PBX's own channels**, the caller's handed over and the consult's placed here on the
//! same control connection, so joining them is the control plane's `bridge` between two calls one
//! application owns. That is why a warm transfer needs nothing of SIP `Replaces`, which a desk phone's
//! attended transfer cannot do without.

use siphon_pbx_core::voice_sessions::VoiceReport;
use siphon_pbx_flow::executor::TransferVerdict;
use tokio::sync::mpsc;

use crate::actor::CallInput;
use crate::originate::Heard;

/// siphon-sip's reason on the end of an originated call whose ring timeout ran out.
const RING_TIMEOUT: &str = "ring timeout";

/// Something that happened on a warm transfer's consult, carried into the caller's own mailbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsultInput {
    /// The destination answered the consult's leg.
    Answered,
    /// The consult's bot says the destination takes the call.
    Accepted,
    /// The consult's bot says the destination will not take it.
    Declined { reason: String },
    /// The consult's bot ended, or its socket went away, without a verdict.
    BotEnded { reason: String },
    /// The consult's leg is over, with siphon-sip's reason and, for one never answered, its final response.
    Ended { reason: String, code: Option<u16> },
    /// The destination's phone pressed transfer. Not a verdict on the consult: the caller's actor answers it from
    /// what it holds, with the consult's own control handle, because it is the consult's call that holds the
    /// REFER and that is where siphon-sip waits for the answer.
    TransferRequested(crate::transfer::Requested),
    /// The transfer the caller's actor accepted for that phone and is carrying out ran past siphon-sip's deadline
    /// for it, which has told the phone it failed.
    TransferTimedOut,
}

/// What the consult's bot is told to do, in words. One definition, in the session module beside the brief.
pub use siphon_pbx_core::voice_sessions::consult_instructions as instructions;

/// What a consult's verdict means for the caller's bot, from what the consult said.
///
/// `answered` is whether the destination had answered before this: a consult that ends after it did is a
/// destination who hung up mid-question, not a phone that never rang.
pub fn verdict_of(input: &ConsultInput, answered: bool) -> Option<(TransferVerdict, String)> {
    let said = |reason: &str| {
        let reason = reason.trim();
        if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        }
    };
    match input {
        ConsultInput::Answered
        | ConsultInput::Accepted
        | ConsultInput::TransferRequested(_)
        | ConsultInput::TransferTimedOut => None,
        ConsultInput::Declined { reason } => Some((
            TransferVerdict::Declined,
            format!("the destination will not take the call{}", said(reason)),
        )),
        ConsultInput::BotEnded { reason } => Some((
            TransferVerdict::Failed,
            format!(
                "the bot consulting the destination ended without a verdict{}",
                said(reason)
            ),
        )),
        ConsultInput::Ended { .. } if answered => Some((
            TransferVerdict::Failed,
            "the destination hung up before saying whether it takes the call".to_owned(),
        )),
        ConsultInput::Ended { reason, .. } if reason == RING_TIMEOUT => Some((
            TransferVerdict::NoAnswer,
            "nobody answered at the destination".to_owned(),
        )),
        ConsultInput::Ended { code, reason } => Some(match code {
            Some(486 | 600) => (TransferVerdict::Busy, "the destination is busy".to_owned()),
            Some(408) => (
                TransferVerdict::NoAnswer,
                "nobody answered at the destination".to_owned(),
            ),
            Some(603) => (
                TransferVerdict::Declined,
                "the destination declined the call".to_owned(),
            ),
            Some(code) => (
                TransferVerdict::Failed,
                format!("the destination could not be reached ({code})"),
            ),
            None => (
                TransferVerdict::Failed,
                format!("the destination could not be reached ({reason})"),
            ),
        }),
    }
}

/// Carry the consult's leg and its session's reports into the caller's mailbox until the leg is over.
///
/// The leg's end is the last thing carried, and the pump stops with it: after that nothing the session says
/// means anything, because there is nobody left to have said it to.
pub async fn pump(
    mut events: mpsc::Receiver<Heard>,
    mut reports: mpsc::Receiver<VoiceReport>,
    inputs: mpsc::Sender<CallInput>,
) {
    let mut reports_open = true;
    loop {
        let input = tokio::select! {
            heard = events.recv() => match heard {
                Some(Heard::Input(CallInput::RingAnswered)) => ConsultInput::Answered,
                Some(Heard::Input(CallInput::VoiceBotGone { reason })) => ConsultInput::BotEnded { reason },
                Some(Heard::Input(CallInput::TransferRequested(requested))) => {
                    ConsultInput::TransferRequested(requested)
                }
                Some(Heard::Input(CallInput::ReferTimedOut)) => ConsultInput::TransferTimedOut,
                Some(Heard::Input(_)) => continue,
                Some(Heard::Ended { reason, code, .. }) => ConsultInput::Ended { reason, code },
                // A consult is not handed back across a reconnect: a caller on hold for one would wait out the
                // whole grace in silence. So a lost connection is the consult's end.
                Some(Heard::Lost) | None => ConsultInput::Ended {
                    reason: "the control connection was lost".to_owned(),
                    code: None,
                },
            },
            report = reports.recv(), if reports_open => match report {
                Some(VoiceReport::Accept) => ConsultInput::Accepted,
                Some(VoiceReport::Decline { reason }) => ConsultInput::Declined { reason },
                Some(VoiceReport::Finished) => ConsultInput::BotEnded {
                    reason: "it finished the conversation".to_owned(),
                },
                Some(VoiceReport::Failed { reason }) => ConsultInput::BotEnded { reason },
                // The session refuses these on a consult before they are ever sent here.
                //
                // Nor does a ready callback, which only a session being prepared takes, and a consult's
                // session is opened live.
                Some(
                    VoiceReport::Chose { .. }
                    | VoiceReport::Transfer(_)
                    | VoiceReport::Originate(_)
                    | VoiceReport::StopRecording(_)
                    | VoiceReport::ReadTransfer(_)
                    | VoiceReport::Ready { .. }
                    | VoiceReport::Join(_),
                ) => continue,
                None => {
                    reports_open = false;
                    continue;
                }
            },
        };
        let over = matches!(input, ConsultInput::Ended { .. });
        if inputs.send(CallInput::Consult(input)).await.is_err() || over {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    /// A carrier that refuses the consult because of the caller ID it was given (`403`) is not tried again
    /// under another: the transfer fails with the carrier's own code, which the bot is told.
    #[test]
    fn a_consult_the_carrier_refuses_with_403_fails_with_that_code() {
        let (verdict, reason) = super::verdict_of(
            &super::ConsultInput::Ended {
                code: Some(403),
                reason: "Forbidden".to_owned(),
            },
            false,
        )
        .expect("a verdict");
        assert_eq!(verdict, super::TransferVerdict::Failed);
        assert!(reason.contains("(403)"), "{reason}");
    }

    use super::*;

    #[test]
    fn each_way_a_consult_can_end_is_a_verdict_and_an_answer_or_an_accept_is_none() {
        assert_eq!(verdict_of(&ConsultInput::Answered, false), None);
        assert_eq!(verdict_of(&ConsultInput::Accepted, true), None);
        let ended = |reason: &str, code| ConsultInput::Ended {
            reason: reason.to_owned(),
            code,
        };
        for (input, answered, verdict) in [
            (
                ConsultInput::Declined {
                    reason: "in a meeting".to_owned(),
                },
                true,
                TransferVerdict::Declined,
            ),
            (
                ConsultInput::BotEnded {
                    reason: String::new(),
                },
                true,
                TransferVerdict::Failed,
            ),
            (
                ended("ring timeout", None),
                false,
                TransferVerdict::NoAnswer,
            ),
            (ended("rejected", Some(486)), false, TransferVerdict::Busy),
            (
                ended("rejected", Some(603)),
                false,
                TransferVerdict::Declined,
            ),
            (ended("rejected", Some(404)), false, TransferVerdict::Failed),
            // Answered first: a hang-up is the destination walking away mid-question, whatever the code.
            (ended("hangup", Some(486)), true, TransferVerdict::Failed),
        ] {
            assert_eq!(
                verdict_of(&input, answered).map(|(verdict, _)| verdict),
                Some(verdict),
                "{input:?}"
            );
        }
        assert_eq!(
            verdict_of(
                &ConsultInput::Declined {
                    reason: "in a meeting".to_owned()
                },
                true
            )
            .map(|(_, reason)| reason),
            Some("the destination will not take the call: in a meeting".to_owned())
        );
    }

    /// A REFER on the consult's leg reaches the caller's mailbox, and the pump goes on after it. The positive
    /// control is the input beside it that the pump still drops.
    #[tokio::test]
    async fn the_pump_carries_a_transfer_request_and_still_drops_what_is_not_the_consults() {
        let (heard, events) = mpsc::channel(8);
        let (_said, reports) = mpsc::channel(8);
        let (inputs, mut mailbox) = mpsc::channel(8);
        tokio::spawn(pump(events, reports, inputs));
        let requested = crate::transfer::Requested {
            refer_to: "sip:203@office.test".to_owned(),
            attended: false,
            from_tag: Some("phone-tag".to_owned()),
            leg: crate::transfer::ReferrerLeg::Dialled,
            dialog: Some("consult-leg@example.invalid".to_owned()),
        };
        heard
            .send(Heard::Input(CallInput::PlaybackFinished))
            .await
            .expect("send");
        heard
            .send(Heard::Input(CallInput::TransferRequested(
                requested.clone(),
            )))
            .await
            .expect("send");
        assert_eq!(
            mailbox.recv().await,
            Some(CallInput::Consult(ConsultInput::TransferRequested(
                requested
            )))
        );
        assert_eq!(verdict_of(&ConsultInput::Answered, true), None);
    }

    #[tokio::test]
    async fn the_pump_carries_the_leg_and_the_verdict_and_stops_at_the_legs_end() {
        let (heard, events) = mpsc::channel(8);
        let (said, reports) = mpsc::channel(8);
        let (inputs, mut mailbox) = mpsc::channel(8);
        let pumping = tokio::spawn(pump(events, reports, inputs));
        heard
            .send(Heard::Input(CallInput::RingAnswered))
            .await
            .expect("send");
        assert_eq!(
            mailbox.recv().await,
            Some(CallInput::Consult(ConsultInput::Answered))
        );
        said.send(VoiceReport::Accept).await.expect("send");
        assert_eq!(
            mailbox.recv().await,
            Some(CallInput::Consult(ConsultInput::Accepted))
        );
        heard
            .send(Heard::Ended {
                reason: "hangup".to_owned(),
                code: None,
                initiator: None,
            })
            .await
            .expect("send");
        assert!(matches!(
            mailbox.recv().await,
            Some(CallInput::Consult(ConsultInput::Ended { .. }))
        ));
        pumping.await.expect("the pump stopped at the leg's end");
        // Nothing after the end: the sender it held is gone.
        assert_eq!(mailbox.recv().await, None);
    }
}
