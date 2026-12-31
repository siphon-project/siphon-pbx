//! A call's control that follows the call across a control-plane reconnect.
//!
//! A call this PBX placed is handed back, after its connection drops, as a new handle on the same channel
//! ([`crate::originate::Reattachments`]). Whatever is driving the call holds its control for the whole call, so
//! it holds this: every verb goes to whichever handle is current, and [`Reattachable::follow`] makes the new
//! one current. The channel is the same, so [`CallControl::channel_id`] is fixed.

use std::sync::{Arc, PoisonError, RwLock};

use crate::control::{
    BotLeg, CallControl, CallerOrigin, HoldSource, ImsLeg, NodeLeg, OutboundLeg, PresentedCaller,
    RecordingFuture, RecordingKind, RingTarget, SourcePlacement, TeamsCaller, TeamsLeg, TeeShape,
    TransferVia, VerbFuture, WhenAnswered,
};
use siphon_pbx_core::call_join::JoinParty;

/// A [`CallControl`] whose handle on the call can be replaced.
pub struct Reattachable {
    channel: String,
    current: RwLock<Arc<dyn CallControl>>,
}

impl Reattachable {
    pub fn new(control: Box<dyn CallControl>) -> Self {
        Self {
            channel: control.channel_id().to_owned(),
            current: RwLock::new(Arc::from(control)),
        }
    }

    /// Send every verb from now on to `control`, the call's new handle.
    pub fn follow(&self, control: Box<dyn CallControl>) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Arc::from(control);
    }

    fn handle(&self) -> Arc<dyn CallControl> {
        Arc::clone(&self.current.read().unwrap_or_else(PoisonError::into_inner))
    }
}

impl CallControl for Reattachable {
    fn channel_id(&self) -> &str {
        &self.channel
    }
    fn bridge(&self, with: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.bridge(with).await })
    }
    fn record_start(
        &self,
        path: String,
        max_secs: u32,
        kind: RecordingKind,
    ) -> RecordingFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.record_start(path, max_secs, kind).await })
    }
    fn record_stop(&self, recording_id: &str) -> VerbFuture<'_> {
        let handle = self.handle();
        let recording_id = recording_id.to_owned();
        Box::pin(async move { handle.record_stop(&recording_id).await })
    }
    fn record_add_source(
        &self,
        recording_id: &str,
        source_channel: &str,
        placement: SourcePlacement,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        let (recording_id, source_channel) = (recording_id.to_owned(), source_channel.to_owned());
        Box::pin(async move {
            handle
                .record_add_source(&recording_id, &source_channel, placement)
                .await
        })
    }
    fn record_remove_source(&self, recording_id: &str, source_channel: &str) -> VerbFuture<'_> {
        let handle = self.handle();
        let (recording_id, source_channel) = (recording_id.to_owned(), source_channel.to_owned());
        Box::pin(async move {
            handle
                .record_remove_source(&recording_id, &source_channel)
                .await
        })
    }
    fn answer_anchored(&self, caller: CallerOrigin) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.answer_anchored(caller).await })
    }
    fn call_is_being_forwarded(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.call_is_being_forwarded().await })
    }
    fn ring(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.ring().await })
    }
    fn play(&self, path: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.play(path).await })
    }
    fn play_looping(&self, path: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.play_looping(path).await })
    }
    fn play_tone_looping(&self, tone: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.play_tone_looping(tone).await })
    }
    fn stop(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.stop().await })
    }
    fn hangup(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.hangup().await })
    }
    fn hangup_with_reason(&self, reason: &'static str) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.hangup_with_reason(reason).await })
    }
    fn reject(&self, code: u16, phrase: &'static str) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.reject(code, phrase).await })
    }
    fn drop_call(&self, reason: &'static str) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.drop_call(reason).await })
    }
    fn dial(
        &self,
        targets: Vec<RingTarget>,
        timeout_ms: u64,
        headers: Vec<(String, String)>,
        presented: Option<PresentedCaller>,
        when_answered: WhenAnswered,
        caller: CallerOrigin,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move {
            handle
                .dial(
                    targets,
                    timeout_ms,
                    headers,
                    presented,
                    when_answered,
                    caller,
                )
                .await
        })
    }
    fn caller_through_teams(&self, caller: TeamsCaller) {
        self.handle().caller_through_teams(caller);
    }
    fn caller_reaches_us_at(&self, host: String) {
        self.handle().caller_reaches_us_at(host);
    }
    fn cancel_dial(&self, reason: &'static str) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.cancel_dial(reason).await })
    }
    fn dial_out(
        &self,
        legs: Vec<OutboundLeg>,
        caller: CallerOrigin,
        timeout_ms: u64,
        when_answered: WhenAnswered,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move {
            handle
                .dial_out(legs, caller, timeout_ms, when_answered)
                .await
        })
    }
    fn answer_with_bot(&self, caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.answer_with_bot(caller, bot, ws_uri).await })
    }
    fn attach_bot(&self, caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.attach_bot(caller, bot, ws_uri).await })
    }
    fn take_over_party(
        &self,
        party: JoinParty,
        origin: CallerOrigin,
        bot: BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.take_over_party(party, origin, bot, ws_uri).await })
    }
    fn join_bot(
        &self,
        whisper_to: Option<JoinParty>,
        origin: CallerOrigin,
        bot: BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.join_bot(whisper_to, origin, bot, ws_uri).await })
    }
    fn end_join(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.end_join().await })
    }
    fn hold_party(&self, party: JoinParty, source: HoldSource) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.hold_party(party, source).await })
    }
    fn release_party(&self, party: JoinParty) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.release_party(party).await })
    }
    fn reject_refer(&self, code: u16, reason: &'static str) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.reject_refer(code, reason).await })
    }
    fn accept_refer_controller(&self, timeout_secs: u32) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.accept_refer_controller(timeout_secs).await })
    }
    fn complete_refer(&self, code: u16, reason: &'static str) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.complete_refer(code, reason).await })
    }
    fn unbridge(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.unbridge().await })
    }
    fn refer(&self, to: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.refer(to).await })
    }
    fn accept_refer_to_aor(
        &self,
        aor: String,
        presented: Option<PresentedCaller>,
        survivor: CallerOrigin,
        browser_only: bool,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move {
            handle
                .accept_refer_to_aor(aor, presented, survivor, browser_only, via)
                .await
        })
    }
    fn accept_refer_to_node(
        &self,
        leg: NodeLeg,
        presented: Option<PresentedCaller>,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move {
            handle
                .accept_refer_to_node(leg, presented, survivor, via)
                .await
        })
    }
    fn accept_refer_out(
        &self,
        leg: OutboundLeg,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.accept_refer_out(leg, survivor, via).await })
    }
    fn accept_refer_to_teams(
        &self,
        leg: TeamsLeg,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.accept_refer_to_teams(leg, survivor, via).await })
    }
    fn accept_refer_to_report_later(&self, timeout_secs: u32) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.accept_refer_to_report_later(timeout_secs).await })
    }
    fn complete_refer(&self, code: u16, reason: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.complete_refer(code, reason).await })
    }
    fn detach_bot(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.detach_bot().await })
    }
    fn attach_tee(&self, stream_id: String, ws_uri: String, shape: TeeShape) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.attach_tee(stream_id, ws_uri, shape).await })
    }
    fn detach_tee(&self, stream_id: String) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.detach_tee(stream_id).await })
    }
    fn attach_split(&self, ws_uri: String, sample_rate: u32) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.attach_split(ws_uri, sample_rate).await })
    }
    fn detach_split(&self) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.detach_split().await })
    }
    fn continue_session(&self, onward: ImsLeg) -> VerbFuture<'_> {
        let handle = self.handle();
        Box::pin(async move { handle.continue_session(onward).await })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A control that says which handle a hang-up reached.
    struct Named {
        name: &'static str,
        hung_up: Arc<Mutex<Vec<&'static str>>>,
    }

    macro_rules! unused {
        ($($name:ident($($argument:ident: $type:ty),*) -> $output:ty;)*) => {
            $(fn $name(&self, $($argument: $type),*) -> $output {
                let _ = ($(&$argument),*);
                Box::pin(async { Ok(()) })
            })*
        };
    }

    impl CallControl for Named {
        fn channel_id(&self) -> &str {
            "channel"
        }
        fn hangup(&self) -> VerbFuture<'_> {
            self.hung_up
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(self.name);
            Box::pin(async { Ok(()) })
        }
        fn record_start(&self, _: String, _: u32, _: RecordingKind) -> RecordingFuture<'_> {
            Box::pin(async { Ok(String::new()) })
        }
        fn caller_through_teams(&self, _: TeamsCaller) {}
        fn caller_reaches_us_at(&self, _: String) {}
        fn dial(
            &self,
            _: Vec<RingTarget>,
            _: u64,
            _: Vec<(String, String)>,
            _: Option<PresentedCaller>,
            _: WhenAnswered,
            _: CallerOrigin,
        ) -> VerbFuture<'_> {
            Box::pin(async { Ok(()) })
        }
        fn dial_out(
            &self,
            _: Vec<OutboundLeg>,
            _: CallerOrigin,
            _: u64,
            _: WhenAnswered,
        ) -> VerbFuture<'_> {
            Box::pin(async { Ok(()) })
        }
        fn accept_refer_to_aor(
            &self,
            _: String,
            _: Option<PresentedCaller>,
            _: CallerOrigin,
            _: bool,
            _: TransferVia,
        ) -> VerbFuture<'_> {
            Box::pin(async { Ok(()) })
        }
        unused! {
            bridge(with: String) -> VerbFuture<'_>;
            record_stop(recording_id: &str) -> VerbFuture<'_>;
            record_add_source(recording_id: &str, source_channel: &str, placement: SourcePlacement) -> VerbFuture<'_>;
            record_remove_source(recording_id: &str, source_channel: &str) -> VerbFuture<'_>;
            answer_anchored(caller: CallerOrigin) -> VerbFuture<'_>;
            ring() -> VerbFuture<'_>;
            call_is_being_forwarded() -> VerbFuture<'_>;
            play(path: String) -> VerbFuture<'_>;
            play_looping(path: String) -> VerbFuture<'_>;
            play_tone_looping(tone: String) -> VerbFuture<'_>;
            stop() -> VerbFuture<'_>;
            hangup_with_reason(reason: &'static str) -> VerbFuture<'_>;
            reject(code: u16, phrase: &'static str) -> VerbFuture<'_>;
            drop_call(reason: &'static str) -> VerbFuture<'_>;
            cancel_dial(reason: &'static str) -> VerbFuture<'_>;
            answer_with_bot(caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_>;
            attach_bot(caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_>;
            take_over_party(party: JoinParty, origin: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_>;
            join_bot(whisper_to: Option<JoinParty>, origin: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_>;
            end_join() -> VerbFuture<'_>;
            hold_party(party: JoinParty, source: HoldSource) -> VerbFuture<'_>;
            release_party(party: JoinParty) -> VerbFuture<'_>;
            reject_refer(code: u16, reason: &'static str) -> VerbFuture<'_>;
            accept_refer_controller(timeout_secs: u32) -> VerbFuture<'_>;
            complete_refer(code: u16, reason: &'static str) -> VerbFuture<'_>;
            unbridge() -> VerbFuture<'_>;
            refer(to: String) -> VerbFuture<'_>;
            accept_refer_to_node(leg: NodeLeg, presented: Option<PresentedCaller>, survivor: CallerOrigin, via: TransferVia) -> VerbFuture<'_>;
            accept_refer_out(leg: OutboundLeg, survivor: CallerOrigin, via: TransferVia) -> VerbFuture<'_>;
            accept_refer_to_teams(leg: TeamsLeg, survivor: CallerOrigin, via: TransferVia) -> VerbFuture<'_>;
            accept_refer_to_report_later(timeout_secs: u32) -> VerbFuture<'_>;
            complete_refer(code: u16, reason: String) -> VerbFuture<'_>;
            detach_bot() -> VerbFuture<'_>;
            attach_tee(stream_id: String, ws_uri: String, shape: TeeShape) -> VerbFuture<'_>;
            detach_tee(stream_id: String) -> VerbFuture<'_>;
            attach_split(ws_uri: String, sample_rate: u32) -> VerbFuture<'_>;
            detach_split() -> VerbFuture<'_>;
            continue_session(onward: ImsLeg) -> VerbFuture<'_>;
        }
    }

    #[tokio::test]
    async fn a_verb_goes_to_the_handle_the_call_was_handed_back_on() {
        let hung_up = Arc::new(Mutex::new(Vec::new()));
        let control = Reattachable::new(Box::new(Named {
            name: "first",
            hung_up: Arc::clone(&hung_up),
        }));
        control.hangup().await.expect("the first handle hangs up");
        control.follow(Box::new(Named {
            name: "second",
            hung_up: Arc::clone(&hung_up),
        }));
        control.hangup().await.expect("the second handle hangs up");
        assert_eq!(
            *hung_up.lock().unwrap_or_else(PoisonError::into_inner),
            vec!["first", "second"],
            "before the call was handed back the first handle is used, after it the second"
        );
        assert_eq!(
            control.channel_id(),
            "channel",
            "the channel is the same across a hand-back"
        );
    }
}
