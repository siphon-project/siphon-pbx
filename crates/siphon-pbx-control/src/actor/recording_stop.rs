//! A voice bot's say over the call's recording: stopping it, and what that leaves behind.
//!
//! The recording is the call's own, held in [`Calling::media`]. A bot stops it by the session token it holds;
//! after a transfer that went through the token is narrowed to that one request (and the read of how the transfer
//! ended) until the call ends.

use super::*;

impl Calling<'_> {
    /// A voice bot asks for the call's recording to be stopped, and is answered at once.
    ///
    /// The recording stopped is the call's own: the one a Record step or the organisation's default
    /// recording asked for, held in [`Calling::media`] and ended through the same verb a bridge ends a part
    /// with. **Not the voicemail recording and not `Action::StopRecording`**, which only ends a message
    /// being left. What the call had recorded up to now stays, and is imported and delivered when the call
    /// ends like any other recording; nothing starts it again, a bridge included.
    ///
    /// Idempotent: a second request, or one on a call with no recording, changes nothing and says which it
    /// was. An engine that refuses leaves the recording as it was, running, and says so.
    pub(super) async fn bot_asks_to_stop_recording(
        &mut self,
        request: siphon_pbx_core::voice_sessions::StopRecordingRequest,
        services: &Services,
    ) {
        let outcome = self.media.stop_recording(self.control).await;
        let answer = match outcome {
            media_intent::StopOutcome::Stopped => {
                self.recording_stopped_by_the_bot = Some(services.clock.now());
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    "a voice bot stopped the call's recording; what was recorded is kept"
                );
                StopRecordingAnswer::Stopped
            }
            media_intent::StopOutcome::AlreadyStopped => StopRecordingAnswer::AlreadyStopped,
            media_intent::StopOutcome::NotRecording => StopRecordingAnswer::NoRecording,
            media_intent::StopOutcome::Refused { reason } => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    reason,
                    "a voice bot asked for the call's recording to stop and the media engine would not stop \
                     it; it may still be running"
                );
                StopRecordingAnswer::Refused { reason }
            }
        };
        if !request.reply.answer(answer) {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                "the voice bot was no longer waiting for the answer to its request to stop recording"
            );
        }
    }

    /// Whether the call's recording was stopped at a bot's request, in which case a Record step is answered
    /// `failed` here. Stopped on request is not undone by a later Record step: the party that asked is the
    /// caller's own bot, and recording again would be the flow overriding it. Said as the step's `failed`
    /// port, never as a recording that is running when it is not.
    pub(super) async fn refuse_a_record_step_after_the_stop(&mut self) -> bool {
        if !self
            .media
            .recording
            .as_ref()
            .is_some_and(|recording| recording.stopped)
        {
            return false;
        }
        tracing::info!(
            sip_call_id = self.sip_call_id,
            "the call's recording was stopped at the bot's request; a Record step does not start it again"
        );
        if self
            .inputs
            .send(CallInput::CallRecordingUnavailable {
                reason: "the recording was stopped at the bot's request".to_owned(),
            })
            .await
            .is_err()
        {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                "the call is over; its recording's answer reaches nobody"
            );
        }
        true
    }

    /// The narrowed session of an earlier transfer goes when the call is over or a later block has the audio,
    /// so the store drains to baseline.
    pub(super) fn close_the_stop_only_session(&mut self, services: &Services) {
        if let Some((token, forwarding)) = self.stop_only.take() {
            services.voice_sessions.close(&token);
            forwarding.abort();
        }
    }

    /// Leave the voice block the flow is leaving. A bot whose transfer was put through keeps its session, narrowed
    /// to stopping the call's recording and reading how the transfer ended, until the call ends: the recording goes
    /// on with the caller and the destination, and the bot may still have to end it. A bot whose queued transfer
    /// ended by the queue's failover keeps it narrowed to the read alone, so a bot polling the transfer is told
    /// `failover` and not left to infer it from a miss. Any other session is closed.
    pub(super) fn leave_voice(&mut self, services: &Services) {
        let (completed, failed_over) = self.voice.as_ref().map_or((false, false), |voice| {
            (voice.transfer_completed, voice.transfer_failed_over)
        });
        if !completed && !failed_over {
            self.release_voice(services);
            return;
        }
        let Some(voice) = self.voice.take() else {
            return;
        };
        // A transfer that went through leaves the recording with the caller and the destination, so the bot may
        // still have to end it. A failover leaves the call with whatever the flow draws, and the bot no say over
        // it: it may only read how the transfer ended. Either way the session is the same one, closed with the
        // call.
        let narrowed = if completed {
            services.voice_sessions.restrict_to_stop(&voice.token)
        } else {
            services
                .voice_sessions
                .restrict_to_transfer_state(&voice.token)
        };
        if narrowed {
            self.stop_only = Some((voice.token, voice.forwarding));
        } else {
            services.voice_sessions.close(&voice.token);
            voice.forwarding.abort();
        }
    }
}

/// Where in the path the bot stopped the recording, by time, so the call's log says why the recording ends
/// before the call does. The delivery's metadata has no field for it.
pub(super) fn note_the_stop(
    trace: &mut Vec<siphon_pbx_flow::executor::TraceEntry>,
    at: jiff::Timestamp,
) {
    let position = trace.partition_point(|entry| entry.at <= at);
    trace.insert(
        position,
        siphon_pbx_flow::executor::TraceEntry {
            at,
            node: None,
            step: siphon_pbx_flow::executor::Step::Note {
                text: "recording stopped at the bot's request".to_owned(),
            },
        },
    );
}
