//! A warm transfer's consult in the call's recording: summed in when the destination answers, taken off
//! before the bridge or when the consult ends, and the engine's word when it comes off by itself.

use super::*;

impl Calling<'_> {
    /// Sum the consult's leg into the caller's recording, now the destination has answered it.
    ///
    /// The caller stays on the left; the destination and the bot speaking to it go on the right, and what the
    /// caller is sent meanwhile (the hold audio) is muted out of the file. So the recording is one part and
    /// true to the clock, with the consult in it.
    ///
    /// Nothing here can fail the call. A recording that is not running, or that the bot stopped, is not
    /// added to; an engine that cannot (no `record_live_sources`) or a refused verb is an `error!` and the
    /// call carries on as it did, with the consult out of the recording.
    pub(super) async fn put_the_consult_in_the_recording(&mut self) {
        let Some(consult) = self.consult.as_mut() else {
            return;
        };
        if consult.over || consult.joined || consult.in_the_recording.is_some() {
            return;
        }
        let Some(recording_id) = self
            .media
            .recording
            .as_ref()
            .filter(|recording| !recording.stopped)
            .and_then(|recording| recording.open.as_ref())
            .map(|open| open.id.clone())
        else {
            tracing::debug!(
                sip_call_id = self.sip_call_id,
                consult_sip_call_id = consult.sip_call_id,
                "the call is not being recorded, so the consult is not added to a recording"
            );
            return;
        };
        match self
            .control
            .record_add_source(&recording_id, &consult.channel, SourcePlacement::CONSULT)
            .await
        {
            Ok(()) => {
                consult.in_the_recording = Some(recording_id.clone());
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    consult_sip_call_id = consult.sip_call_id,
                    recording_id,
                    "the consult is summed into the caller's recording"
                );
            }
            Err(error) => tracing::error!(
                sip_call_id = self.sip_call_id,
                consult_sip_call_id = consult.sip_call_id,
                recording_id,
                %error,
                "the consult could not be added to the caller's recording (the media engine may lack \
                 `record_live_sources`, siphon-rtp 1.4.0); the call goes on and the consult is not in \
                 the recording"
            ),
        }
    }

    /// The engine says a source came off a recording of this call.
    pub(super) fn recording_source_removed(
        &mut self,
        recording_id: &str,
        source_channel: Option<&str>,
        reason: &str,
    ) {
        let ours = self.consult.as_mut().filter(|consult| {
            source_channel == Some(consult.channel.as_str())
                && consult.in_the_recording.as_deref() == Some(recording_id)
        });
        let known = matches!(reason, "requested" | "source_ended" | "source_released");
        if let Some(consult) = ours {
            consult.in_the_recording = None;
        }
        if known {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                recording_id,
                source_channel,
                reason,
                "a source came off the call's recording, which goes on"
            );
        } else {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                recording_id,
                source_channel,
                reason,
                "a source came off the call's recording for a reason this release does not know"
            );
        }
    }
}

/// Take a consult off the caller's recording, which goes on.
///
/// A call that is already gone has nothing to take it off, which is no fault; anything else is logged and the
/// call carries on, because a recording is a record of the call and not a part of it.
pub(super) async fn take_a_source_off(
    control: &dyn CallControl,
    sip_call_id: &str,
    consult_sip_call_id: &str,
    recording_id: &str,
    source_channel: &str,
) {
    match control
        .record_remove_source(recording_id, source_channel)
        .await
    {
        Ok(()) => tracing::debug!(
            sip_call_id,
            consult_sip_call_id,
            recording_id,
            "the consult is being taken off the caller's recording"
        ),
        Err(VerbError::Gone) => tracing::debug!(
            sip_call_id,
            consult_sip_call_id,
            recording_id,
            "the call was gone before the consult could be taken off its recording"
        ),
        Err(error) => tracing::warn!(
            sip_call_id,
            consult_sip_call_id,
            recording_id,
            %error,
            "the consult could not be taken off the caller's recording"
        ),
    }
}
