//! The one place that talks to the control-plane client: a handed-over call's verbs and events.

use siphon_control_client::proto::sip::{
    BridgeRole, SipEvent, TransferOutcomePayload, TransferStage,
};
use siphon_control_client::sip::{
    PlayRepeat, SourceInput, SourceOptions, StreamMode, StreamOptions, TransferDial, TransferTarget,
};
use siphon_control_client::{
    Call, CallEvent, ControlError, ControlErrorCode, PlayOptions, PlaySource,
};
use siphon_pbx_core::siphon_sip::{
    ANCHOR_PROFILE, BROWSER_ANCHOR_PROFILE, PHONE_ANCHOR_PROFILE, WHATSAPP_PROFILE,
    browser_voice_bot_profile_name, voice_bot_profile_name, whatsapp_voice_bot_profile_name,
};
use siphon_pbx_core::voice_bot_media::BotMedia;
use tokio::sync::mpsc;

use crate::actor::CallInput;
use crate::control::{
    BotLeg, CallControl, CallerOrigin, HoldSource, ImsLeg, NodeLeg, OutboundLeg, PresentedCaller,
    RecordedSide, RecordingFuture, RecordingKind, RingTarget, SourcePlacement, TeamsCaller,
    TeamsHop, TeamsLeg, TeeShape, TransferVia, VerbError, VerbFuture, WhenAnswered,
};
use crate::legs::{Branch, BranchEnd};
use siphon_pbx_core::call_join::JoinParty;
use siphon_pbx_core::calls::LegOutcome;
use siphon_pbx_core::trunks;
use siphon_pbx_flow::executor::TransferVerdict;
use tracing::warn;

/// The arguments of a `record_start`, for what `kind` says is being recorded.
///
/// A message is what the caller says, mono, in a WAV. A call is both directions in one stereo Ogg Opus
/// file: siphon-rtp writes the caller decoded on the left and what the other side is sent on the right,
/// and it does so across a voice bot's takeover too, as one file with one `recording_finished`. The
/// extension of `path` is chosen by the caller to match: the engine writes to exactly the path it is
/// given.
fn record_start_arguments(path: &str, max_secs: u32, kind: RecordingKind) -> serde_json::Value {
    let max_duration_ms = u64::from(max_secs) * 1000;
    match kind {
        RecordingKind::Message => serde_json::json!({
            "direction": "ingress", "channels": "mono", "path": path,
            "max_duration_ms": max_duration_ms,
        }),
        RecordingKind::Call => serde_json::json!({
            "format": "ogg_opus", "direction": "both", "channels": "stereo", "path": path,
            "max_duration_ms": max_duration_ms,
        }),
    }
}

/// The SDK's way of saying where an added source goes, from this crate's.
fn source_options(placement: SourcePlacement) -> SourceOptions {
    let input = |side: RecordedSide| match side {
        RecordedSide::None => SourceInput::None,
        RecordedSide::Left => SourceInput::Left,
        RecordedSide::Right => SourceInput::Right,
    };
    let options = SourceOptions::default()
        .ingress(input(placement.ingress))
        .egress(input(placement.egress));
    if placement.mute_owner_egress {
        options.mute_owner_egress()
    } else {
        options
    }
}

/// A handed-over call on the control plane.
pub struct LiveCall {
    call: Call,
    /// Set when the call came in through Microsoft Teams: what every answer and dial presents back to the
    /// caller. Set once, before anything answers or rings (see [`CallControl::caller_through_teams`]), so a
    /// cell that is only ever written once is all it needs.
    teams: std::sync::OnceLock<TeamsCaller>,
    /// Set when the call is another node's signed hop: the host every Contact that node is shown names. See
    /// [`CallControl::caller_reaches_us_at`].
    reached_at: std::sync::OnceLock<String>,
}

impl LiveCall {
    pub fn new(call: Call) -> Self {
        Self {
            call,
            teams: std::sync::OnceLock::new(),
            reached_at: std::sync::OnceLock::new(),
        }
    }

    /// Put a transfer's new leg in the place of the party it replaces, by the verb `via` names.
    ///
    /// Accepting a REFER and replacing the callee are one machinery (siphon-sip's `replace_peer` runs the
    /// same one with no REFER on the wire), taking the same target, media profile and identity arguments, so
    /// each way of reaching a target is built once and handed here.
    async fn place_a_transfer(
        &self,
        via: TransferVia,
        target: TransferTarget,
        profile: &str,
        dial: TransferDial,
    ) -> Result<(), VerbError> {
        match via {
            TransferVia::AcceptingTheRefer => self
                .call
                .accept_refer_dialling(Some(&target), Some(TERMINATE), Some(profile), &dial)
                .await
                .map_err(verb_error),
            // The reply says the INVITE is on the wire and nothing more: `PeerReplaced` or `ReplaceFailed`
            // says how it went, and reaches the call's actor as an event.
            TransferVia::ReplacingTheCallee => self
                .call
                .replace_peer_dialling(
                    &target,
                    None,
                    Some(profile),
                    Some(REPLACEMENT_RING_SECS),
                    &dial,
                )
                .await
                .map(|_reply| ())
                .map_err(verb_error),
        }
    }

    /// The Contact host the caller is shown, when it came in through Teams or is another node's hop.
    fn caller_contact_host(&self) -> Option<&str> {
        self.teams
            .get()
            .map(|caller| caller.contact_host.as_str())
            .or_else(|| self.reached_at.get().map(String::as_str))
    }
}

impl CallControl for LiveCall {
    fn channel_id(&self) -> &str {
        self.call.channel_id()
    }

    fn bridge(&self, with: String) -> VerbFuture<'_> {
        Box::pin(async move {
            // No `on_peer_hangup` and no `profile`: the SDK leaves both out, which takes siphon-sip's
            // own defaults — either party hanging up ends the other, and each leg keeps the media
            // profile it was answered under. Both are what a pickup wants, and naming either would be
            // pinning a copy of a default here. See `CallControl::bridge`.
            self.call
                .bridge(&with, None)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn caller_through_teams(&self, caller: TeamsCaller) {
        if let Err(refused) = self.teams.set(caller)
            && self.teams.get() != Some(&refused)
        {
            // Never reached by the actor, which says it once; and siphon-sip would refuse a second, different
            // host once a response has gone out, so the first one is the one that stands.
            tracing::error!(
                kept = ?self.teams.get(),
                refused = refused.contact_host,
                "a call was said to come through Teams twice with two different hosts; the first stands"
            );
        }
    }

    fn caller_reaches_us_at(&self, host: String) {
        if let Err(refused) = self.reached_at.set(host) {
            // Never reached: the hop path says it once. The first stands for the reason a Teams host does.
            tracing::error!(
                kept = ?self.reached_at.get(),
                refused,
                "a hop's caller was given two Contact hosts; the first stands"
            );
        }
    }

    fn record_start(
        &self,
        path: String,
        max_secs: u32,
        kind: RecordingKind,
    ) -> RecordingFuture<'_> {
        Box::pin(async move {
            let reply = self
                .call
                .command(
                    "record_start",
                    record_start_arguments(&path, max_secs, kind),
                )
                .await
                .map_err(verb_error)?;
            reply
                .get("recording_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| VerbError::Refused {
                    code: "invalid_reply".to_owned(),
                    message: "record_start returned no recording id".to_owned(),
                })
        })
    }

    fn record_stop(&self, recording_id: &str) -> VerbFuture<'_> {
        let recording_id = recording_id.to_owned();
        Box::pin(async move {
            self.call
                .command(
                    "record_stop",
                    serde_json::json!({"recording_id": recording_id}),
                )
                .await
                .map(|_| ())
                .map_err(verb_error)
        })
    }
    fn record_add_source(
        &self,
        recording_id: &str,
        source_channel: &str,
        placement: SourcePlacement,
    ) -> VerbFuture<'_> {
        let (recording_id, source_channel) = (recording_id.to_owned(), source_channel.to_owned());
        Box::pin(async move {
            self.call
                .record_add_source(&recording_id, &source_channel, source_options(placement))
                .await
                .map_err(verb_error)
        })
    }

    fn record_remove_source(&self, recording_id: &str, source_channel: &str) -> VerbFuture<'_> {
        let (recording_id, source_channel) = (recording_id.to_owned(), source_channel.to_owned());
        Box::pin(async move {
            self.call
                .record_remove_source(&recording_id, &source_channel)
                .await
                .map_err(verb_error)
        })
    }

    fn call_is_being_forwarded(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command(
                    "progress",
                    forwarding_notice_arguments(self.caller_contact_host()),
                )
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn ring(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command("ring", ring_verb_arguments(self.caller_contact_host()))
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn answer_anchored(&self, caller: CallerOrigin) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command(
                    "answer",
                    answer_arguments(anchor_profile(caller), None, self.caller_contact_host()),
                )
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn play(&self, path: String) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .play(PlaySource::File(path), PlayOptions::default())
                .await
                .map_err(verb_error)
        })
    }

    fn play_looping(&self, path: String) -> VerbFuture<'_> {
        Box::pin(async move {
            let reply = self
                .call
                .command("play", looping_play_arguments(&path))
                .await
                .map_err(verb_error)?;
            // **The reply is read, and that is what makes a silent failure loud.** siphon-sip answers a
            // `play` with the engine's own `duration_ms` whenever the engine reported one, and an endless
            // prompt reports none (`play_accept`, v1.13.0; `engine/play.rs`: "an uncapped endless one — a
            // `repeat_times: inf` prompt — reports none"). So a duration coming back means the engine
            // armed a playback that ends, which is the fault siphon-sip 1.13.0 fixed: before it, the
            // `inf` token was dropped by the argument reader and the verb still answered `ok`, so a
            // caller on hold heard the music once and then silence for the rest of their wait. Nothing
            // else anywhere notices that — not the verb, not the call, not the log — which is why it is
            // checked here rather than trusted.
            warn_if_the_loop_ends(&reply, "the hold music");
            Ok(())
        })
    }

    fn play_tone_looping(&self, tone: String) -> VerbFuture<'_> {
        Box::pin(async move {
            let reply = self
                .call
                .command("play", looping_tone_arguments(&tone))
                .await
                .map_err(verb_error)?;
            warn_if_the_loop_ends(&reply, "the ringback tone");
            Ok(())
        })
    }

    fn stop(&self) -> VerbFuture<'_> {
        Box::pin(async move { self.call.stop().await.map_err(verb_error) })
    }

    fn hangup(&self) -> VerbFuture<'_> {
        Box::pin(async move { self.call.hangup().await.map_err(verb_error) })
    }

    fn hangup_with_reason(&self, reason: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .hangup_with_reason(reason)
                .await
                .map_err(verb_error)
        })
    }

    fn reject(&self, code: u16, phrase: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .reject(code, Some(phrase))
                .await
                .map_err(verb_error)
        })
    }

    fn drop_call(&self, reason: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command("drop", serde_json::json!({"reason": reason}))
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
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
        Box::pin(async move {
            let mut arguments = ring_arguments(
                &targets,
                timeout_ms,
                &headers,
                presented.as_ref(),
                when_answered,
                caller,
                self.teams.get().is_some(),
            );
            present_to_the_caller(&mut arguments, self.caller_contact_host());
            self.call
                .command("dial", arguments)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn continue_session(&self, onward: ImsLeg) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command("route", continue_arguments(&onward))
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn cancel_dial(&self, reason: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            // The SDK's typed verb, not a hand-built frame: it is the one place the argument shape and
            // the `reason` default are written down, and `siphon-control-client` has carried it since
            // 0.8.0. The reply is held by siphon-sip until the cancelled dial has reported `DialFailed`,
            // so awaiting this is awaiting the dial's end.
            self.call
                .cancel_dial(Some(reason))
                .await
                .map_err(verb_error)
        })
    }

    fn dial_out(
        &self,
        legs: Vec<OutboundLeg>,
        caller: CallerOrigin,
        timeout_ms: u64,
        when_answered: WhenAnswered,
    ) -> VerbFuture<'_> {
        Box::pin(async move {
            // Legs built by [`crate::actor::outbound_leg`] are never a WhatsApp caller's, so this is the
            // adapter refusing what no caller of it can send, rather than choosing media for it.
            refuse_a_breakout(caller, &legs)?;
            crate::whatsapp_dial::refuse(caller, &legs)?;
            let mut arguments = outbound_arguments(
                &legs,
                caller,
                self.teams.get().is_some(),
                timeout_ms,
                when_answered,
            );
            present_to_the_caller(&mut arguments, self.caller_contact_host());
            self.call
                .command("dial", arguments)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn answer_with_bot(&self, caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_> {
        Box::pin(async move {
            let profile = bot_profile(caller, bot.media);
            let arguments = with_media_flags(
                answer_arguments(profile, Some(&ws_uri), self.caller_contact_host()),
                "answer",
                &bot,
            );
            tracing::info!(
                profile,
                media = bot.media.as_str(),
                media_flags = %arguments.get("media_flags").unwrap_or(&serde_json::Value::Null),
                "answering the caller with a voice bot as its far side"
            );
            self.call
                .command("answer", arguments)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn attach_bot(&self, caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_> {
        Box::pin(async move {
            let arguments = with_resumed(
                with_media_flags(
                    bot_bridge_arguments(caller, bot.media, &ws_uri),
                    "stream_start",
                    &bot,
                ),
                bot.resumed,
            );
            tracing::info!(
                profile = bot_profile(caller, bot.media),
                media = bot.media.as_str(),
                media_flags = %arguments.get("media_flags").unwrap_or(&serde_json::Value::Null),
                "handing the answered caller's leg to a voice bot"
            );
            self.call
                .command("stream_start", arguments)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn take_over_party(
        &self,
        party: JoinParty,
        origin: CallerOrigin,
        bot: BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_> {
        Box::pin(async move {
            let arguments = take_over_arguments(party, origin, &bot, &ws_uri);
            tracing::info!(
                party = party.as_str(),
                profile = bot_profile(origin, bot.media),
                media = bot.media.as_str(),
                media_flags = %arguments.get("media_flags").unwrap_or(&serde_json::Value::Null),
                "handing one party of the call to a voice bot a listener brought in"
            );
            let reply = self
                .call
                .command("stream_start", arguments)
                .await
                .map_err(verb_error)?;
            let Some(took) = took_another_party(&reply, party) else {
                return Ok(());
            };
            // The bot holds a party the listener did not ask for: give it back rather than leave the wrong
            // person talking to a bot, and refuse the join so the listener hears why.
            tracing::error!(
                asked = engine_party(party),
                took = %took,
                %reply,
                "siphon-sip took a different party than the take-over asked for; giving it back"
            );
            if let Err(error) = self
                .call
                .command("stream_stop", serde_json::json!({ "mode": "bridge" }))
                .await
            {
                tracing::error!(
                    %error,
                    "the bot that took the wrong party could not be detached; it holds the call until it lets go"
                );
            }
            Err(VerbError::Refused {
                code: "InvalidState".to_owned(),
                message: format!(
                    "the media engine took {took} for a take-over of the {}",
                    engine_party(party)
                ),
            })
        })
    }

    fn join_bot(
        &self,
        whisper_to: Option<JoinParty>,
        origin: CallerOrigin,
        bot: BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_> {
        Box::pin(async move {
            let arguments = join_arguments(whisper_to, origin, &bot, &ws_uri);
            tracing::info!(
                whisper_to = whisper_to.map(JoinParty::as_str),
                profile = bot_profile(origin, bot.media),
                media = bot.media.as_str(),
                media_flags = %arguments.get("media_flags").unwrap_or(&serde_json::Value::Null),
                "putting a voice bot a listener brought in onto the call"
            );
            self.call
                .command("stream_start", arguments)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn end_join(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command("stream_stop", end_join_arguments())
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn hold_party(&self, party: JoinParty, source: HoldSource) -> VerbFuture<'_> {
        Box::pin(async move {
            let reply = self
                .call
                .command("play", hold_party_arguments(party, &source))
                .await
                .map_err(verb_error)?;
            warn_if_the_loop_ends(
                &reply,
                "the hold music for the party a take-over left behind",
            );
            Ok(())
        })
    }

    fn release_party(&self, party: JoinParty) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command("stop", release_party_arguments(party))
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn reject_refer(&self, code: u16, reason: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .reject_refer(code, Some(reason))
                .await
                .map_err(verb_error)
        })
    }

    fn unbridge(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .unbridge(None)
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn refer(&self, to: String) -> VerbFuture<'_> {
        Box::pin(async move { self.call.refer(&to).await.map_err(verb_error) })
    }

    fn accept_refer_to_aor(
        &self,
        aor: String,
        presented: Option<PresentedCaller>,
        survivor: CallerOrigin,
        browser_only: bool,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        Box::pin(async move {
            self.place_a_transfer(
                via,
                TransferTarget::Aor(aor),
                transfer_to_phone_profile(survivor, browser_only),
                transfer_dial_to_a_phone(presented.as_ref()),
            )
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
        Box::pin(async move {
            self.place_a_transfer(
                via,
                TransferTarget::Uri(leg.uri.clone()),
                node_profile(survivor, false),
                transfer_dial_to_a_node(&leg, presented.as_ref()),
            )
            .await
        })
    }

    fn accept_refer_out(
        &self,
        leg: OutboundLeg,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        Box::pin(async move {
            refuse_a_breakout(survivor, std::slice::from_ref(&leg))?;
            let profile = outbound_profile(survivor, leg.carrier_media, self.teams.get().is_some());
            self.place_a_transfer(
                via,
                TransferTarget::Uri(leg.uri.clone()),
                profile,
                transfer_dial_to_a_carrier(&leg),
            )
            .await
        })
    }

    fn accept_refer_to_teams(
        &self,
        leg: TeamsLeg,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_> {
        Box::pin(async move {
            let hop = leg.first_hop();
            self.place_a_transfer(
                via,
                TransferTarget::Uri(hop.uri.clone()),
                teams_profile(survivor),
                transfer_dial_to_teams(&leg),
            )
            .await
        })
    }

    fn accept_refer_to_report_later(&self, timeout_secs: u32) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .accept_refer_controller(Some(timeout_secs))
                .await
                .map_err(verb_error)
        })
    }

    fn complete_refer(&self, code: u16, reason: String) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .complete_refer(code, Some(&reason))
                .await
                .map_err(verb_error)
        })
    }

    fn detach_bot(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                // `mode` is the whole of it: a tee detach and a bridge detach are the same verb and
                // siphon-sip refuses one that names neither, so leaving it out would take the tee off a
                // call that has one and answer `ok` on a call that does not.
                .command("stream_stop", serde_json::json!({ "mode": "bridge" }))
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn attach_tee(&self, stream_id: String, ws_uri: String, shape: TeeShape) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .command("stream_start", tee_arguments(&stream_id, &ws_uri, shape))
                .await
                .map(|_reply| ())
                .map_err(verb_error)
        })
    }

    fn detach_tee(&self, stream_id: String) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                // The SDK's own frame: `mode: tee` (the same verb serves a bridge, and leaving it out would
                // take the bot off a call that has one) plus the `stream_id`, so only this tee goes and
                // the call's other tees keep running.
                .stream_stop_tee(&stream_id)
                .await
                .map_err(verb_error)
        })
    }

    fn attach_split(&self, ws_uri: String, sample_rate: u32) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .stream_start_with(&ws_uri, StreamOptions::split().sample_rate(sample_rate))
                .await
                .map_err(verb_error)
        })
    }

    fn detach_split(&self) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .stream_stop_with(StreamMode::Split)
                .await
                .map_err(verb_error)
        })
    }
}

/// The three events that name a branch of a dial, and which of them carries an outcome.
///
/// siphon-sip is a back-to-back user agent, so every phone or carrier a dial rings is its own SIP dialog
/// on a Call-ID siphon-sip generated. These are the only thing that ties such a leg to the call that
/// placed it; without them a controller holds every leg of every call in its capture and cannot say which
/// call any of them belongs to. Documented in siphon-sip's control-plane reference under `dial`, present
/// since 1.11.0.
///
/// These are the wire names, which is what [`SipEvent::as_str`] yields and what [`branch`] dispatches on.
/// The event *kind* is matched as the SDK's typed variant instead: from siphon-control-client 0.7.0 all
/// four dial events have one, so reaching for them as an opaque `SipEvent::Other` name compiles and
/// matches nothing.
const DIAL_BRANCH: &str = "DialBranch";
const DIAL_ANSWERED: &str = "DialAnswered";
const DIAL_BRANCH_FAILED: &str = "DialBranchFailed";

/// The `cause` a `DialBranchFailed` carries for a phone that answered a bridging dial and then could not
/// be joined to the caller — it rejected the bridge's re-INVITE, or the bridge could not start at all.
/// siphon-sip hangs that phone up and bridges the next phone to answer instead, so the dial carries on:
/// this is one branch's outcome and never the ring's.
///
/// Recognised here but still stored as [`LegOutcome::Unrecognised`]. Naming it would widen the
/// `call_legs.outcome` CHECK, which is a migration, and it would be the only thing in one. What it buys
/// as it stands is that a perfectly ordinary ring group stops reporting a cause this release has never
/// heard of.
const BRIDGE_FAILED: &str = "bridge_failed";

/// What a playback event's `origin` says when siphon-sip started the playback rather than the flow: the
/// ringback a bridging dial plays to the answered caller while the phones alert (siphon-sip 1.11.1).
///
/// Reading it is not a nicety. The ringback's own `PlayFinished` is otherwise indistinguishable from a
/// prompt's, so the flow would take a greeting it is still in the middle of as finished and step on while
/// the ring it started is still running. And it is not a one-off: over a single ring the ringback is held
/// back while a prompt plays, stopped before a bridge re-points the caller, and started again when a
/// bridge fails and phones are still ringing.
const RINGBACK: &str = "ringback";

/// The `accept_refer` mode in which **siphon-sip dials the target** and joins it to the party that
/// stays, reporting the whole outcome to the referrer on the REFER's own subscription.
///
/// Named rather than left to the default, although the default is this: `b2bua.default_refer_mode`
/// decides what an unnamed mode means (`resolved_default_refer_mode`, siphon-sip v1.13.1), and that is
/// a deployment-wide setting, while which mode a transfer needs is a property of this verb's
/// arguments. The other modes are not alternatives here — `transparent` relays the REFER and dials
/// nothing, and refuses every identity argument and the `{aor}` target with it, and `controller` dials
/// nothing and refuses the same arguments, leaving the whole move to be built out of `unbridge`,
/// `bridge` and `replace_peer` with the referrer's leg released at the wrong moment if the ordering is
/// got wrong. Terminate mode is the one that takes a routing decision from the controller and carries
/// it out, which is exactly the division of labour this feature wants: we decide where the call goes
/// and what it shows, siphon-sip moves the parties.
const TERMINATE: &str = "terminate";

/// How long a transfer placed by replacing the callee rings its target, in seconds: the longest a phone is
/// left ringing for a transfer the owning node is holding the other node's REFER for. A phone is rung for
/// 30 seconds by default; this is longer than that and shorter than the wait for the owner's answer
/// ([`siphon_pbx_core::live_call_registry::TRANSFER_ANSWER_DEADLINE`]).
const REPLACEMENT_RING_SECS: u32 = 45;

/// What a transfer to one of the organisation's own phones presents, and nothing else.
///
/// No `next_hop`: an `{aor}` target is reached over the flow its phone registered on, and siphon-sip
/// refuses the two together. No asserted identity either — that is for a trusted carrier hop, and a
/// desk phone is neither.
///
/// The display name travels with the URI, empty included, for the reason a ring's does: siphon-sip
/// drops the caller's own display name from a leg that names a `from` unless one is named too.
fn transfer_dial_to_a_phone(presented: Option<&PresentedCaller>) -> TransferDial {
    match presented {
        Some(caller) => TransferDial {
            from: Some(caller.uri.clone()),
            from_display: Some(caller.display.clone()),
            ..TransferDial::default()
        },
        None => TransferDial::default(),
    }
}

/// How a transfer's new leg reaches an extension registered on another node: that node's siphon-sip as the
/// `next_hop`, the signed hop header the other node's controller serves it by, and this node's cluster
/// address as the Contact host, which is what [`node_target`] sends for a ring. The phone is shown the party
/// handed over, as it is for a phone on this node ([`transfer_dial_to_a_phone`]).
fn transfer_dial_to_a_node(leg: &NodeLeg, presented: Option<&PresentedCaller>) -> TransferDial {
    TransferDial {
        next_hop: Some(leg.next_hop.clone()),
        from: presented.map(|caller| caller.uri.clone()),
        from_display: presented.map(|caller| caller.display.clone()),
        headers: vec![(
            siphon_pbx_core::cluster_hop::HEADER.to_owned(),
            leg.hop.clone(),
        )],
        contact_host: Some(leg.contact_host.clone()),
        ..TransferDial::default()
    }
}

/// What a transfer out presents to the carrier: exactly what [`outbound_arguments`] puts on a call
/// out's own target, built from the same [`OutboundLeg`].
///
/// `next_hop` is what makes the INVITE leave by the trunk the organisation's outbound flow chose
/// rather than by wherever the request URI happens to resolve, and `from` is what a carrier keying its
/// account lookup on the `From` user needs. Left unset, siphon-sip builds the leg from the referring
/// phone's own INVITE, which presents an extension — the fault that made calls out fail until the
/// trunk identity was settled per branch, arriving by a second door.
fn transfer_dial_to_a_carrier(leg: &OutboundLeg) -> TransferDial {
    TransferDial {
        next_hop: Some(leg.next_hop.clone()),
        // The trunk's own account answers the new leg's challenge, and its later ones.
        credentials: leg.client_credentials(),
        from: leg.from.clone(),
        p_asserted_identity: leg.p_asserted_identity.clone(),
        headers: leg.headers.clone(),
        ..TransferDial::default()
    }
}

/// How a transfer's new leg reaches a Teams user: through Microsoft's first proxy, presenting the
/// organisation's derived trunk as the Contact host (siphon-sip 1.24.0 takes `contact_host` on
/// `accept_refer`), with the leg's own identity. The transfer carries the party that stays's own offer, as
/// a connecting dial does, so no early offer is asked for. The proxy's certificate is checked by the gateway
/// row the next hop resolves to, as an originate's is.
fn transfer_dial_to_teams(leg: &TeamsLeg) -> TransferDial {
    let identity = leg.identity();
    TransferDial {
        next_hop: Some(leg.first_hop().next_hop.clone()),
        from: identity.from,
        from_display: identity.from_display,
        p_asserted_identity: identity.p_asserted_identity,
        headers: identity.headers,
        contact_host: Some(leg.contact_host().to_owned()),
        ..TransferDial::default()
    }
}

/// Whether a playback event is siphon-sip's own ringback rather than something the flow asked for.
fn is_the_ringback(payload: &serde_json::Value) -> bool {
    payload.get("origin").and_then(serde_json::Value::as_str) == Some(RINGBACK)
}

/// Which party of the call a `TransferRequested` says pressed transfer.
///
/// siphon-sip writes `"a"` for the party the call came from and `"b"` for the party it was connected
/// to, settled by dialog identity rather than by which socket the REFER arrived on
/// (`call.request_direction`, v1.13.1).
///
/// **An absent or unrecognised value reads as the caller**, which is what every REFER that could reach
/// a controller before siphon-sip 1.13.0 was: the interception was keyed on the REFER's own Call-ID,
/// and only the caller's dialog has the Call-ID a channel stands on. So the fallback is the behaviour
/// of the release that had no field, and it is the safe direction — the caller's entitlement is
/// settled by the registrar, which is the stronger of the two tests, and a dialled leg misread as the
/// caller would be checked against the registration of a party that is not it. Logged rather than
/// taken quietly, because on the pinned siphon-sip it should never happen.
fn referrer_leg(leg: Option<&str>, channel: &str) -> crate::transfer::ReferrerLeg {
    match leg {
        Some("b") => crate::transfer::ReferrerLeg::Dialled,
        Some("a") => crate::transfer::ReferrerLeg::Caller,
        other => {
            tracing::warn!(
                channel,
                referrer_leg = other,
                "a transfer request did not say which party of the call asked for it; reading it as \
                 the caller's, which is what every transfer that reached a controller before \
                 siphon-sip 1.13.0 was"
            );
            crate::transfer::ReferrerLeg::Caller
        }
    }
}

/// The branch a `DialBranch`, `DialAnswered` or `DialBranchFailed` payload names.
///
/// A leg is its `leg_id` and the Call-ID its INVITE carries: without the Call-ID there is no way back to
/// the leg's own traffic, so a payload naming neither is reported and dropped rather than kept as a leg
/// nobody can look at.
fn branch(event: &str, payload: &serde_json::Value) -> Option<Branch> {
    let text = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let (Some(leg_id), Some(sip_call_id)) = (text("leg_id"), text("leg_sip_call_id")) else {
        tracing::warn!(
            event,
            %payload,
            "a dial branch names no leg, so the call cannot keep it"
        );
        return None;
    };
    let code = payload
        .get("code")
        .and_then(serde_json::Value::as_u64)
        .and_then(|code| u16::try_from(code).ok());
    let ended = match event {
        // Created: its INVITE goes out next, so there is no outcome yet.
        DIAL_BRANCH => None,
        // An answer carries no `cause` of its own: the event is the cause.
        DIAL_ANSWERED => Some(BranchEnd {
            outcome: LegOutcome::Answered,
            code,
            reason: None,
        }),
        DIAL_BRANCH_FAILED => {
            let cause = text("cause").unwrap_or_default();
            let outcome = LegOutcome::parse(&cause).unwrap_or_else(|| {
                if cause == BRIDGE_FAILED {
                    tracing::debug!(
                        leg = leg_id,
                        "a phone answered and could not be bridged onto the caller, so it was hung up \
                         and the next phone to answer is tried; this release keeps the leg without an \
                         outcome of its own for that"
                    );
                } else {
                    tracing::warn!(
                        event,
                        cause,
                        leg = leg_id,
                        "a dial branch ended for a reason this release does not know; keeping the leg \
                         without naming what happened to it"
                    );
                }
                LegOutcome::Unrecognised
            });
            Some(BranchEnd {
                outcome,
                code,
                reason: text("reason"),
            })
        }
        // `input_for` calls this for exactly the three events above, so this is a programming error
        // rather than anything off the wire: it names no branch rather than inventing one.
        other => {
            tracing::error!(
                event = other,
                leg = leg_id,
                "a dial branch was read from an event that names none; this release knows DialBranch, \
                 DialAnswered and DialBranchFailed"
            );
            return None;
        }
    };
    Some(Branch {
        leg_id,
        sip_call_id,
        // Only a branch that resolved an `{aor}` target names one; a URI dialled as written names none.
        aor: text("aor"),
        target: text("target").unwrap_or_default(),
        ended,
    })
}

/// Which ring outcome a `DialFailed` payload (`{code, reason, timed_out}`) is: a timeout is no answer,
/// a busy code is busy, and anything else (unreachable, declined, no registered contact) is
/// unreachable.
///
/// **None when the dial ended because the caller hung up** (`cause: "caller_hangup"`, siphon-sip's
/// `DIAL_BRIDGE_CALLER_GONE`). siphon-sip cancels the phones a bridge dial is ringing when the caller
/// leaves and reports that `DialFailed` just before the call's own `StasisEnd`
/// (`src/dispatcher/b2bua/bye.rs`, read at 1.22.2; the cause is there since 1.11.1). Read as a
/// failure it reached the flow first and took the ring's unavailable port, so the trace and the CDR
/// showed the call going on to whatever was drawn there (a voicemail the caller never heard) before
/// the hang-up landed. The `StasisEnd` that follows is what ends the call, at the ring, and the
/// phones' legs are already settled by their own branch events.
fn dial_failed(payload: &serde_json::Value) -> Option<CallInput> {
    if payload.get("cause").and_then(serde_json::Value::as_str) == Some(DIAL_CAUSE_CALLER_GONE) {
        tracing::debug!("the dial ended because the caller hung up; the call's own end follows");
        return None;
    }
    let timed_out = payload
        .get("timed_out")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let code = payload
        .get("code")
        .and_then(serde_json::Value::as_u64)
        .and_then(|code| u16::try_from(code).ok());
    Some(if timed_out {
        CallInput::RingNoAnswer
    } else if matches!(code, Some(486 | 600)) {
        // 486 Busy Here, 600 Busy Everywhere.
        CallInput::RingBusy
    } else {
        // The far end's own response rides along: a call going out whose flow catches nothing tells
        // the caller what the carrier said rather than a refusal this PBX made up.
        CallInput::RingUnavailable { code }
    })
}

/// The `cause` siphon-sip puts on a `DialFailed` whose phones it cancelled because the caller hung up.
const DIAL_CAUSE_CALLER_GONE: &str = "caller_hangup";

/// What siphon-sip's "no registered contact" refusal says, at the front of the message.
///
/// The discriminator has to be the message because the code is not one: `dial` answers `NotFound`
/// both for a channel that has gone and for an address-of-record nobody is registered under
/// (siphon-sip 1.10.0, `src/control/sip_adapter/routing.rs`: `"call is gone"` against
/// `DialError::NoContacts` → `"no registered contact for <aor>"`, and `"no registered contact for any
/// target"` when every target resolved to nothing).
///
/// Matched on this one known string rather than by excluding the gone ones, so a `NotFound` message
/// this does not recognise still means what it has always meant. Getting that the wrong way round
/// would turn a gone call into a live one on every verb, not just `dial`.
const NO_REGISTERED_CONTACT: &str = "no registered contact";

/// What the end of a bot's bridge means for the flow.
///
/// Branching on the reason rather than on the event's own `unexpected` flag, which is
/// `reason != detached` and so covers two cases the flow must not act on:
///
///   * **`call_ended`** — the bridge went with the call. The call's own end is already on its way and is
///     what the flow acts on; taking the bot's unavailable port here would race it and record a call the
///     caller hung up on as one whose bot failed.
///   * **`detached`** — this side asked for it.
///
/// What is left is the bot going away on a call that is still up, which is the case worth acting on: a
/// takeover bridge is the caller's **only** far side, so a bot that has gone leaves a live call with
/// nobody on it. It reaches the flow as the block's unavailable port rather than as a hang-up, so a flow
/// that drew somewhere to go when the bot fails goes there.
///
/// A bot that reports its decision and then closes its socket arrives here too, a moment after the
/// report — by which time the flow has left the block, and this is ignored. That ordering is the bot's
/// to keep: report first, then close.
/// What siphon-sip's verdict on a REFER means for the bot that asked for it.
///
/// `completed` is siphon-sip's `TransferCompleted` (a terminating NOTIFY carrying a `2xx`); every other
/// stage is a `TransferFailed`. The REFER answered with a final refusal of its own, or challenged with no
/// credentials to answer it, is the far side declining to carry a transfer out at all, which is what
/// `refused` tells the bot; a terminating NOTIFY with a failure in it is the far side having tried the
/// destination and failed, read by its status like a dial's.
pub(crate) fn refer_settled(completed: bool, outcome: &TransferOutcomePayload) -> CallInput {
    if completed {
        return CallInput::ReferCompleted;
    }
    let said = match (outcome.code, outcome.reason.as_deref()) {
        (Some(code), Some(reason)) if !reason.is_empty() => format!(" ({code} {reason})"),
        (Some(code), _) => format!(" ({code})"),
        _ => String::new(),
    };
    let (verdict, reason) = match outcome.stage {
        TransferStage::Rejected | TransferStage::Unauthorized => (
            TransferVerdict::Refused,
            format!("the caller's side refused the transfer{said}"),
        ),
        TransferStage::Refused => match outcome.code {
            Some(486 | 600) => (
                TransferVerdict::Busy,
                format!("the destination is busy{said}"),
            ),
            Some(408 | 480 | 487) => (
                TransferVerdict::NoAnswer,
                format!("nobody answered at the destination{said}"),
            ),
            Some(603) => (
                TransferVerdict::Declined,
                format!("the destination declined the call{said}"),
            ),
            _ => (
                TransferVerdict::Failed,
                format!("the caller's side could not reach the destination{said}"),
            ),
        },
        TransferStage::CallEnded => (
            TransferVerdict::Failed,
            "the call ended before the transfer was reported on".to_owned(),
        ),
        _ => (
            TransferVerdict::Failed,
            format!("the caller's side gave no usable verdict on the transfer{said}"),
        ),
    };
    CallInput::ReferSettled { verdict, reason }
}

/// The engine's word for the party a bot took, as the actor reads it: the offerer is the caller, the answerer
/// the callee (the inverse of `engine_party`).
fn took_party(
    party: siphon_control_client::proto::ws_bridge::BridgeParty,
) -> crate::actor::TookParty {
    use crate::actor::TookParty;
    use siphon_control_client::proto::ws_bridge::BridgeParty;
    match party {
        BridgeParty::Offerer => TookParty::Named(JoinParty::Caller),
        BridgeParty::Answerer => TookParty::Named(JoinParty::Callee),
        _ => TookParty::Unrecognised,
    }
}

fn bridge_ended(reason: &str) -> Option<CallInput> {
    match reason {
        "detached" | "call_ended" => None,
        other => Some(CallInput::VoiceBotGone {
            reason: match other {
                "server_closed" => "the bot closed its connection".to_owned(),
                "server_stopped" => "the bot stopped the stream".to_owned(),
                "transport_error" => "the connection to the bot failed".to_owned(),
                // siphon-sip 1.31.0: a standby took the call over and restored it as two parties, without
                // the bot. The call goes on, so the flow or the listener's join hears it like any bot that
                // went away.
                "restored" => "the call was restored without the bot".to_owned(),
                unknown => format!("the bot's connection ended ({unknown})"),
            },
        }),
    }
}

/// What a control-plane error means for the call.
pub(crate) fn verb_error(error: ControlError) -> VerbError {
    match error {
        ControlError::Command {
            code: ControlErrorCode::NotFound,
            message,
            ..
        } => {
            if message.contains(NO_REGISTERED_CONTACT) {
                VerbError::TargetNotFound(message)
            } else {
                VerbError::Gone
            }
        }
        ControlError::Command {
            code,
            message,
            details,
            ..
        } => VerbError::Refused {
            code: format!("{code:?}"),
            message: with_refusal_details(message, details.as_ref()),
        },
        other => VerbError::Connection(other.to_string()),
    }
}

/// A refusal's message with the machine-readable `reason` and engine `token` siphon-sip 1.32.0 sends beside it
/// (`join_leg_refused`, `join-leg-...`), so the log of a bridge the media engine would not join says which
/// refusal it was. A refusal with no details keeps its message as it was.
fn with_refusal_details(message: String, details: Option<&serde_json::Value>) -> String {
    let field = |name: &str| {
        details
            .and_then(|details| details.get(name))
            .and_then(serde_json::Value::as_str)
    };
    match (field("reason"), field("token")) {
        (None, None) => message,
        (Some(reason), None) => format!("{message} (reason {reason})"),
        (None, Some(token)) => format!("{message} (engine token {token})"),
        (Some(reason), Some(token)) => format!("{message} (reason {reason}, engine token {token})"),
    }
}

/// A recording session's verbs (see [`crate::siprec`]). `accept` records a two-party session as one stereo Ogg
/// Opus file, the participant the first `participantstreamassoc` sends on the left, which is the format and
/// layout of a call this PBX records itself, so its upload carries the same kind of audio.
impl crate::siprec::SiprecControl for LiveCall {
    fn remember<'a>(&'a self, taken: &'a crate::siprec::Taken) -> VerbFuture<'a> {
        Box::pin(async move {
            let started_at = taken.started_at.to_string();
            let recipients = taken.recipients_variable();
            let mut variables = vec![
                (crate::siprec::VARIABLE_KEY, taken.key.as_str()),
                (crate::siprec::VARIABLE_STARTED_AT, started_at.as_str()),
                (crate::siprec::VARIABLE_RECIPIENTS, recipients.as_str()),
            ];
            if let Some(tenant) = taken.first_tenant() {
                variables.push((crate::siprec::VARIABLE_TENANT, tenant.as_str()));
            }
            let source = taken.source.map(|source| source.to_string());
            if let Some(source) = source.as_deref() {
                variables.push((crate::siprec::VARIABLE_SOURCE, source));
            }
            for (name, value) in variables {
                self.call.set_var(name, value).await.map_err(verb_error)?;
            }
            Ok(())
        })
    }

    fn accept<'a>(&'a self, directory: &'a str) -> VerbFuture<'a> {
        Box::pin(async move {
            self.call
                .command(
                    "accept",
                    serde_json::json!({
                        "format": "ogg_opus",
                        "channels": "stereo",
                        "path": directory,
                    }),
                )
                .await
                .map(|_| ())
                .map_err(verb_error)
        })
    }

    fn reject(&self, code: u16, reason: &'static str) -> VerbFuture<'_> {
        Box::pin(async move {
            self.call
                .reject(code, Some(reason))
                .await
                .map_err(verb_error)
        })
    }
}

/// Forward a recording session's events to its actor until the channel ends.
pub async fn pump_siprec_events(call: Call, sender: mpsc::Sender<crate::siprec::SessionInput>) {
    while let Some(event) = call.next_event().await {
        let Some(input) = siprec_input_for(&event) else {
            continue;
        };
        let ended = matches!(input, crate::siprec::SessionInput::Ended { .. });
        if sender.send(input).await.is_err() || ended {
            return;
        }
    }
}

/// What one event of a recording session means to its actor: the session's end with its files, and the
/// channel's end. The per-file `RecordingFinished` and the mid-call `RecordingMetadataUpdated` are not
/// needed, because `RecordingSessionEnded` repeats both, final.
pub(crate) fn siprec_input_for(event: &CallEvent) -> Option<crate::siprec::SessionInput> {
    match &event.kind {
        SipEvent::StasisEnd => Some(crate::siprec::SessionInput::Ended {
            reason: event
                .payload
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
        }),
        SipEvent::Other(name) if name == "RecordingSessionEnded" => Some(
            crate::siprec::SessionInput::SessionEnded(event.payload.clone()),
        ),
        _ => None,
    }
}

/// What a `StasisEnd` payload says: `{reason, code?, response?, initiator?}` (siphon-sip's control plane).
/// The one reading of it, shared by a call the flows drive and a call this PBX placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StasisEnd {
    pub reason: String,
    /// The SIP status, when siphon-sip named one. A value outside 100..=699 is no status and is logged.
    pub code: Option<u16>,
    /// The party whose BYE ended the call, from siphon-sip's `initiator` (`caller` / `callee`).
    pub initiator: Option<crate::actor::HangupParty>,
}

impl StasisEnd {
    pub(crate) fn read(payload: &serde_json::Value) -> Self {
        let code = payload
            .get("code")
            .and_then(serde_json::Value::as_u64)
            .and_then(|code| u16::try_from(code).ok())
            .filter(|code| {
                let valid = (100..=699).contains(code);
                if !valid {
                    tracing::error!(
                        code,
                        "siphon-sip ended a call with a status outside 100..=699; ignored"
                    );
                }
                valid
            });
        Self {
            reason: payload
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_owned(),
            code,
            initiator: payload
                .get("initiator")
                .and_then(serde_json::Value::as_str)
                .and_then(crate::actor::HangupParty::parse),
        }
    }
}

/// Forward a call's events to its actor until the call ends: its keypresses, when a prompt finishes
/// (or fails), and the end itself. When the stream closes without an end, dropping the sender tells
/// the actor.
pub async fn pump_events(call: Call, sender: mpsc::Sender<CallInput>) {
    while let Some(event) = call.next_event().await {
        if event.kind == SipEvent::StasisEnd {
            let end = StasisEnd::read(&event.payload);
            // The actor may already be done with the call; then nobody needs to hear this.
            let _ = sender
                .send(CallInput::Ended {
                    reason: end.reason,
                    code: end.code,
                    initiator: end.initiator,
                })
                .await;
            return;
        }
        if let Some(input) = input_for(&event, call.channel_id())
            && sender.send(input).await.is_err()
        {
            // The actor is done with the call; nothing more to forward.
            return;
        }
    }
}

/// What one event of a handed-over call means to the flow, or `None` when it means nothing to it.
///
/// Split out of [`pump_events`] so the mapping can be tested without a control connection: this is the
/// part that has twice been silently wrong across an SDK bump (the bridge events reached for as opaque
/// names, then the dial events reached for that way after 0.7.0 typed them), and neither fault is visible
/// to a `FakeControl` test, which scripts [`CallInput`]s directly and never comes through here. The
/// terminating `StasisEnd` stays in the loop, because it ends the pump rather than producing an input.
///
/// An event this release does not act on returns `None` and is logged — never an error and never an end,
/// so a newer siphon-sip or SDK that sends something unknown cannot fail or drop a call.
pub(crate) fn input_for(event: &CallEvent, channel: &str) -> Option<CallInput> {
    match &event.kind {
        // Handled by the caller, which has to end the pump rather than return an input.
        SipEvent::StasisEnd => None,
        SipEvent::ChannelDtmfReceived => {
            match event.dtmf().and_then(|dtmf| dtmf.digit.chars().next()) {
                Some(key) => Some(CallInput::Digit { key }),
                None => {
                    tracing::debug!(channel, "a keypress carried no digit");
                    None
                }
            }
        }
        // siphon-sip's own ringback, not the flow's prompt: the flow never asked for it and must not
        // read its end as its greeting's. See [`RINGBACK`].
        SipEvent::PlayFinished | SipEvent::PlayStarted if is_the_ringback(&event.payload) => {
            tracing::debug!(
                channel,
                event = %event.kind,
                "the ringback the caller hears while the phones alert; the flow's own prompts are \
                 the only playbacks it hears about"
            );
            None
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
        // A branch of the dial now under way: one leg of this call, named on its way out and named
        // again with its outcome. `DialAnswered` is also the dial's answer, which the actor takes
        // from the same input.
        //
        // `DialFailed`'s own `branches` roll-call is deliberately not read: siphon-sip settles and
        // reports every branch still open *before* it builds `DialFailed`
        // (`dial_branches.rs::control_dial_branches_for_failure`), so the list only repeats the
        // branches already delivered here.
        //
        // Typed variants, not opaque names: from siphon-control-client 0.7.0 these four carry one, so
        // the `SipEvent::Other` arm they used to arrive on matches nothing. That is the same trap the
        // bridge events fell into below, pointing the other way, and it is silent — the events still
        // arrive and are logged as needing no action, so a ring would never report answered and a
        // dial's failure would never reach a port. Pinned by
        // `the_dial_events_are_the_sdks_typed_ones_and_not_opaque_names`.
        SipEvent::DialBranch | SipEvent::DialAnswered | SipEvent::DialBranchFailed => {
            branch(event.kind.as_str(), &event.payload).map(CallInput::Branch)
        }
        // A dial's failure or timeout: the caller stays parked, so the flow takes the ring's
        // busy / unreachable / no-answer port.
        SipEvent::DialFailed => dial_failed(&event.payload),
        // The bot's socket is open and the engine is streaming the caller's audio to it. Worth a
        // line of its own because everything that can go wrong above the media path looks identical
        // from outside — a socket that connects, a bot that reports healthy, and silence — so this
        // is the one line that says which side of that boundary to look at.
        //
        // Both of these are typed variants of the SDK's own, not `Other`: reaching for `Other` here
        // looked right, compiled, and matched nothing — the events arrived and were logged as needing
        // no action. Only a live call found it.
        SipEvent::WsBridgeStarted => {
            event
                .ws_bridge_started()
                .map(|bridge| CallInput::VoiceBotAttached {
                    stream_id: bridge.stream_id,
                    sample_rate: bridge.sample_rate,
                    took: bridge.party.map(took_party),
                })
        }
        SipEvent::WsBridgeEnded => event
            .ws_bridge_ended()
            .and_then(|bridge| bridge_ended(&bridge.reason)),
        // A phone pressed transfer: siphon-sip is holding its REFER un-answered and waiting for
        // `accept_refer` or `reject_refer`. **There is a three-second deadline on the answer**
        // (`control.limits.handoff_deadline_ms`), after which siphon-sip declines it `603` itself, so
        // nothing on this path waits for anything.
        //
        // Typed, which is this function's whole subject: the SDK has carried this variant since 0.5.0
        // and still does at 0.8.0, which added `referrer_leg` and `referrer_sip_call_id` to
        // `TransferRequestedPayload`.
        SipEvent::TransferRequested => match event.transfer_requested() {
            Some(payload) => Some(CallInput::TransferRequested(crate::transfer::Requested {
                refer_to: payload.refer_to,
                attended: payload.replaces.is_some(),
                from_tag: payload.from_tag,
                leg: referrer_leg(payload.referrer_leg.as_deref(), channel),
                dialog: payload.referrer_sip_call_id,
            })),
            // The event arrived and could not be read, which is still a phone waiting on an answer.
            // Reported as a transfer naming nobody rather than dropped, so the actor declines it in
            // milliseconds instead of leaving it to the deadline.
            None => {
                tracing::warn!(
                    channel,
                    %event.payload,
                    "a phone asked for a transfer and the request could not be read; declining it"
                );
                Some(CallInput::TransferRequested(crate::transfer::Requested {
                    refer_to: String::new(),
                    attended: false,
                    from_tag: None,
                    leg: crate::transfer::ReferrerLeg::Caller,
                    dialog: None,
                }))
            }
        },
        // A transfer this application accepted to carry out ran past its deadline: siphon-sip has told the phone
        // it failed and refuses a later report.
        SipEvent::TransferTimedOut => Some(CallInput::ReferTimedOut),
        // The tee's socket is open and the engine has settled the wire shape. Carried rather than
        // only logged because the shape is the one thing about a tee this side cannot work out: the
        // engine degrades `direction: both` to caller-only on a call with one party, and then forces
        // mono — so whether this tee can tell the two speakers apart at all is in `channels` here and
        // nowhere else. A typed variant, not `Other`: the same mistake the bridge events record.
        // The verdict on a REFER this call sent for a voice bot's transfer: exactly one of these two
        // follows each REFER (`TransferProgress` before it is read as nothing: progress decides nothing).
        SipEvent::TransferCompleted | SipEvent::TransferFailed => {
            Some(match event.transfer_outcome() {
                Some(outcome) => refer_settled(event.kind == SipEvent::TransferCompleted, &outcome),
                // Unreadable, and still the end of a transfer something is waiting on: reported as one
                // that failed rather than dropped, so the bot is answered and the caller kept.
                None => CallInput::ReferSettled {
                    verdict: TransferVerdict::Failed,
                    reason:
                        "the caller's side reported on the transfer in a form this release cannot \
                             read"
                            .to_owned(),
                },
            })
        }
        SipEvent::WsTeeStarted => event.ws_tee_started().map(|tee| CallInput::TeeAttached {
            stream_id: tee.stream_id,
            direction: tee.direction,
            channels: tee.channels,
            sample_rate: tee.sample_rate,
        }),
        // The engine's own count of the audio it handed over, which is the only independent evidence
        // that the copy carried anything. A tee that attaches and streams nothing is the failure this
        // feature is most likely to have — socket open, verb accepted, transcript empty — and it
        // looks identical from here to one that worked.
        SipEvent::WsTeeEnded => event.ws_tee_ended().map(|tee| CallInput::TeeEnded {
            stream_id: tee.stream_id,
            reason: tee.reason,
            unexpected: tee.unexpected,
            frames_sent: tee.frames_sent.unwrap_or_default(),
            frames_dropped: tee.frames_dropped.unwrap_or_default(),
        }),
        // A transfer completing. siphon-sip sends this and no `ChannelBridged` for it, so nothing else tells
        // a call that its pair was re-formed.
        SipEvent::PeerReplaced => event
            .peer_replaced()
            .map(|replaced| CallInput::PeerReplaced {
                target_sip_call_id: replaced.target_sip_call_id,
                origin: replaced.origin,
            }),
        // The counterpart: the replacement did not happen. Exactly one of the two follows each, and a desk
        // phone's blind transfer that nobody reports the outcome of would be a leg left ringing on the record.
        SipEvent::ReplaceFailed => event
            .replace_failed()
            .map(|failed| CallInput::ReplaceFailed {
                status: failed.status,
                call_kept: failed.call_kept,
                origin: failed.origin,
            }),
        // The split's two events. Typed by the SDK, so nothing here parses JSON by hand: `channels` is the
        // only place anything says which SIP party is on which side of the stereo stream, and `isolated` is
        // the engine's own word for whether the call is now silent.
        SipEvent::WsSplitStarted => {
            event
                .ws_split_started()
                .map(|split| CallInput::TranslationStarted {
                    stream_id: split.stream_id,
                    channels: split.channels,
                })
        }
        SipEvent::WsSplitEnded => event
            .ws_split_ended()
            .map(|split| CallInput::TranslationEnded {
                stream_id: split.stream_id,
                reason: split.reason,
                isolated: split.isolated,
            }),
        // A source `record_add_source` added has come off a recording that goes on: the consult of a warm
        // transfer, taken off on request, because its call ended or because its media moved with a bridge.
        SipEvent::RecordingSourceRemoved => {
            match serde_json::from_value::<
                siphon_control_client::proto::sip::RecordingSourceRemovedPayload,
            >(event.payload.clone())
            {
                Ok(removed) => Some(CallInput::RecordingSourceRemoved {
                    recording_id: removed.recording_id,
                    source_channel: removed.source_channel,
                    reason: removed.reason,
                }),
                Err(error) => {
                    tracing::warn!(
                        channel,
                        %error,
                        "a RecordingSourceRemoved event could not be read"
                    );
                    None
                }
            }
        }
        SipEvent::Other(name) if name == "RecordingFinished" => {
            Some(CallInput::RecordingFinished {
                recording_id: event
                    .payload
                    .get("recording_id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                failed: event
                    .payload
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
                    == Some("error"),
                // The engine's own count of the audio it wrote. Worth carrying rather than
                // rediscovering from the file: a zero here is the engine saying the recording is
                // empty, which is otherwise only learned by reading the WAV back and failing to
                // parse audio out of it, three seconds later and as something that reads like a
                // storage fault.
                engine_duration_ms: event
                    .payload
                    .get("duration_ms")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or_default(),
            })
        }
        // **The bridge has formed, so the media engine's session for this call has been replaced** and
        // everything attached to its audio is gone. See `crate::media_intent` for the whole of why, and
        // in particular for why this event and not `DialAnswered`: siphon-sip adopts the pair's fresh
        // engine session in `bridge_complete` BEFORE it publishes this, so this is the first moment at
        // which asking again lands on the new session rather than on the one about to be deleted.
        //
        // **Only the anchor's own copy is acted on.** siphon-sip pushes this on both bridged channels,
        // each naming the other leg; the peer's copy describes a leg nothing of ours is attached to, and
        // acting on it would aim an attachment at the wrong party.
        //
        // Note that the SDK's own doc on `BridgeRole::Anchor` says the anchor "keeps its media session —
        // its ports and everything attached to them survive the bridge". That is true of a bridge between
        // two legs already relaying and **false** of a bridge onto a caller the flow answered and
        // anchored, which is the shape every recorded call takes. The payload does not distinguish the
        // two — `anchored` means "the pair lives on the engine", true either way — so nothing here tries
        // to, and `media_session_replaced` is written to be correct on both.
        SipEvent::ChannelBridged => match event.channel_bridged() {
            Some(bridged) if bridged.role == BridgeRole::Anchor => {
                Some(CallInput::MediaSessionReplaced {
                    anchored: bridged.anchored,
                })
            }
            Some(bridged) => {
                tracing::debug!(
                    channel,
                    role = ?bridged.role,
                    "a bridge formed on a leg this call holds nothing against"
                );
                None
            }
            // Loud rather than quiet: this is the one event that says what is attached to the call's
            // audio has to be asked for again, and a payload that cannot be read means a recording
            // silently stops at the bridge.
            None => {
                tracing::error!(
                    channel,
                    "a bridge formed and its payload could not be read, so anything attached to this \
                     call's audio cannot be asked for again"
                );
                None
            }
        },
        // **A bridge the call asked for was refused**, after the `bridge` verb itself answered: the verb's
        // reply is only the local action. Both legs are as they were. Carried to the call's own path, where
        // a warm transfer waiting on its join fails on it; anywhere else it changes nothing.
        SipEvent::BridgeFailed => match event.bridge_failed() {
            Some(failed) => Some(CallInput::BridgeFailed {
                stage: failed.stage.as_str().to_owned(),
                code: failed.code,
                // Not a typed field of the SDK's payload: a bridging dial the media engine would not join
                // reports `join_leg_refused: <engine token>` here (siphon-sip 1.32.0).
                reason: event
                    .payload
                    .get("reason")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned),
            }),
            None => {
                tracing::error!(
                    channel,
                    "a bridge failed and its payload could not be read, so a transfer waiting on it \
                     would hear nothing"
                );
                None
            }
        },
        // **A joined pair the engine parted** (siphon-sip 1.32.0) leaves both legs answered with no audio, so it
        // is carried to the call, which ends. Any other reason is a bridge somebody asked to part, which this
        // PBX never does (it has no `unbridge`), so it changes nothing here.
        SipEvent::ChannelUnbridged => match event.channel_unbridged() {
            Some(parted) if matches!(parted.reason.as_str(), "join_error" | "join_ended") => {
                Some(CallInput::BridgeParted {
                    reason: parted.reason,
                    peer_sip_call_id: parted.peer_sip_call_id,
                })
            }
            Some(parted) => {
                tracing::debug!(
                    channel,
                    reason = parted.reason,
                    "a bridge was parted on a leg this call holds nothing against"
                );
                None
            }
            None => {
                tracing::error!(
                    channel,
                    "a bridge was parted and its payload could not be read, so a joined call the engine parted \
                     would be left up with no audio"
                );
                None
            }
        },
        // The caller's own leg went to answered. A dial's answer arrives as `DialAnswered` above,
        // which names the branch that took it; this stays because the caller leg can be answered
        // without a dial — and because the actor ignores whichever of the two arrives second.
        SipEvent::ChannelStateChange
            if event
                .payload
                .get("state")
                .and_then(serde_json::Value::as_str)
                == Some("answered") =>
        {
            Some(CallInput::RingAnswered)
        }
        other => {
            tracing::debug!(
                channel,
                event = %other,
                "an event on a handed-over call needs no action"
            );
            None
        }
    }
}

/// The media profile an anchored answer names, which is what gates and aims the caller's own leg at the
/// relay.
///
/// An anchored answer is one leg — the caller, with the engine as the far side — so unlike a dial there is
/// no second party whose gate could be loosened by getting this wrong in the other direction. What is at
/// stake is only whether the caller is heard at all: a phone of ours puts its LAN address in `c=` and
/// sends from its NAT's public binding, so the gate has to be built on the address its signalling came
/// from or the relay refuses everything it sends and plays the prompt at an address nobody is at. A
/// carrier signals an address its media really leaves, and gating that one on its signalling address
/// would be a guess where the signalled address is a fact, so it keeps the plain anchor.
fn anchor_profile(caller: CallerOrigin) -> &'static str {
    match caller {
        CallerOrigin::RegisteredPhone => PHONE_ANCHOR_PROFILE,
        // A browser's leg is ICE-lite and DTLS-SRTP, and ICE is what verifies its address, so it takes no
        // source hint; see [`siphon_pbx_core::siphon_sip::BROWSER_ANCHOR_PROFILE`].
        CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall => BROWSER_ANCHOR_PROFILE,
        // Meta's leg is SDES-SRTP with Opus and takes no hint; see
        // [`siphon_pbx_core::siphon_sip::WHATSAPP_PROFILE`].
        CallerOrigin::WhatsApp => WHATSAPP_PROFILE,
        CallerOrigin::Elsewhere | CallerOrigin::ClusterNode => ANCHOR_PROFILE,
    }
}

/// Which bot profile a leg handed to a voice bot carries — the same split, for the same reason: one of our
/// phones signals a LAN address and needs the hint, a carrier signals one its media really leaves and hinting
/// it would be a guess.
///
/// **One rule for both ways a bot can be given a leg**, whether it answers the call or is attached to one
/// already answered, so the two cannot drift apart.
///
/// On the attach path the split makes no difference to the wire, and that is worth stating rather than
/// leaving as a coincidence: the source hint is the only field these two profiles differ in, and an attach
/// reads none of the gating fields at all (the gate is already installed on the leg the bot is given). The
/// same name is sent anyway, because a second rule for choosing a bot's profile is a second rule to keep in
/// step with this one.
///
/// **And by the bot's own media setting** (`media`): who owns turn taking on the call, the engine or the bot.
/// The pair is mapped to a rendered profile name by `siphon_sip::voice_bot_profile_name`, the same function
/// the renderer walks, so a name chosen here is always one siphon-sip was started with. On the attach path
/// this one does reach the wire: the engine reads the uplink processing off the named profile.
fn bot_profile(caller: CallerOrigin, media: BotMedia) -> &'static str {
    match caller {
        CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall => {
            browser_voice_bot_profile_name(media)
        }
        CallerOrigin::WhatsApp => whatsapp_voice_bot_profile_name(media),
        CallerOrigin::RegisteredPhone => voice_bot_profile_name(media, true),
        CallerOrigin::Elsewhere | CallerOrigin::ClusterNode => voice_bot_profile_name(media, false),
    }
}

/// The `stream_start` arguments that hand an already-answered leg to the bot at `ws_uri`.
///
/// **`profile` is the whole reason this is a function rather than a literal at the call site.** It names the
/// same media profile [`bot_profile`] gives the answer path, which is what makes a bot behind a greeting hear
/// the call exactly as one that answered it does; siphon-sip reads the named profile's answer half and the
/// engine takes the wire rate and the uplink processing off it. A frame without it leaves the bot on the
/// engine's defaults: the leg's own narrowband rate, and the canceller, the detector and barge-in all off.
///
/// Built by hand rather than through the SDK's `StreamOptions` because the pinned 0.5.0 has no `profile`
/// field. On the wire it is one JSON key, so carrying it needs no dependency bump.
fn bot_bridge_arguments(caller: CallerOrigin, media: BotMedia, ws_uri: &str) -> serde_json::Value {
    serde_json::json!({
        "ws_uri": ws_uri,
        // Named rather than inferred: the same verb serves a tee, and siphon-sip refuses one that names
        // neither mode.
        "mode": "bridge",
        "profile": bot_profile(caller, media),
    })
}

/// A takeover's `stream_start` arguments with the per-attach `metadata` the bot reads in the `start` frame its
/// socket opens with (siphon-control-client's `StreamOptions::metadata`): `{"resumed": "breakout"}` when the
/// caller is handed back after leaving a queue by its breakout key.
///
/// **A hand-over that resumes nothing gets the arguments back untouched**, with no `metadata` key, so a first
/// attach and a warm transfer's hand-back send the frame they always did. siphon-sip refuses `metadata` on a
/// tee or a split, which is why it rides only on the bridge this builds for a bot.
fn with_resumed(
    mut arguments: serde_json::Value,
    resumed: Option<siphon_pbx_flow::executor::Resumed>,
) -> serde_json::Value {
    let Some(resumed) = resumed else {
        return arguments;
    };
    if let Some(object) = arguments.as_object_mut() {
        object.insert(
            "metadata".to_owned(),
            serde_json::json!({ "resumed": resumed.as_str() }),
        );
    }
    arguments
}

/// Add to a hand-over's `metadata` why a listener brought the bot in: `{"joined": {"mode", "party"?,
/// "reason"}}`, which the bot reads in the `start` frame its socket opens with. Merged into the `metadata`
/// [`with_resumed`] may already have made, never replacing it; a hand-over that joined nothing gets the
/// arguments back untouched.
fn with_joined(
    mut arguments: serde_json::Value,
    joined: Option<&crate::control::JoinedAs>,
) -> serde_json::Value {
    let Some(joined) = joined else {
        return arguments;
    };
    let mut note = serde_json::json!({
        "mode": joined.mode.as_str(),
        "reason": joined.reason,
    });
    if let (Some(party), Some(fields)) = (joined.party, note.as_object_mut()) {
        fields.insert("party".to_owned(), party.as_str().into());
    }
    if let Some(object) = arguments.as_object_mut() {
        let metadata = object
            .entry("metadata")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(fields) = metadata.as_object_mut() {
            fields.insert("joined".to_owned(), note);
        }
    }
    arguments
}

/// The engine's word for a party of a two-party call, for `party` and `whisper_to`: the caller is the
/// `offerer`, the call's first leg (siphon-sip's `from_tag` leg), and the callee the `answerer`.
///
/// **Never the PBX's own words on the wire**: siphon-sip 1.31.0 refuses any other value `bad_request`
/// (before 1.31.0 it ignored `party` and took the offerer whatever was asked). The API, the path and the
/// bot's brief keep `caller` and `callee`, which is what an integrator and a bot reason in.
fn engine_party(party: JoinParty) -> &'static str {
    match party {
        JoinParty::Caller => "offerer",
        JoinParty::Callee => "answerer",
    }
}

/// The party a take-over's `stream_start` reply says the bot took, when it is not the one asked for: `None` when
/// the reply names `party` as asked.
///
/// siphon-sip 1.31.0 answers a takeover `{channel, state: "bridged", party}`, `party` being the one it asked the
/// engine for (it refuses an answerer up front on an engine without `ws_takeover_party`). A reply naming another
/// party, or none, is a siphon-sip that did not honour `party` (before 1.31.0 it ignored the argument and took
/// the offerer whatever was asked), so it is never taken as done. This guards siphon-sip; the engine's own word,
/// `WsBridgeStarted.party`, is checked by the actor when it arrives (`took_party`). A join's reply
/// (`state: "joined"`) has no `party` and is not checked here.
fn took_another_party(reply: &serde_json::Value, asked: JoinParty) -> Option<String> {
    match reply.get("party").and_then(serde_json::Value::as_str) {
        Some(took) if took == engine_party(asked) => None,
        Some(took) => Some(format!("the {took}")),
        None => Some("a party it did not name".to_owned()),
    }
}

/// The `stream_start` arguments that give one party of a bridged call to a listener's bot: the bridge a
/// takeover has always been, with `party` naming which of the two it replaces (siphon-sip 1.31.0).
///
/// **`party` is always sent, `caller` included**, so what the listener asked for is what the engine is told
/// rather than what its default happens to be.
fn take_over_arguments(
    party: JoinParty,
    origin: CallerOrigin,
    bot: &BotLeg,
    ws_uri: &str,
) -> serde_json::Value {
    let mut arguments = bot_bridge_arguments(origin, bot.media, ws_uri);
    arguments["party"] = engine_party(party).into();
    with_joined(
        with_resumed(
            with_media_flags(arguments, "stream_start", bot),
            bot.resumed,
        ),
        bot.joined.as_ref(),
    )
}

/// The `stream_start` arguments that put a listener's bot onto a bridged call as a third voice
/// (`mode: "join"`), or as one that speaks to a single party (`whisper_to`). Absent `whisper_to` is the
/// three-way join: the field is left out, never sent as `null`.
///
/// **A join runs no processing on the bot's uplink**: the bot hears a mono mix of both parties, and
/// siphon-rtp 1.12.0 refuses a join whose profile asks for echo cancellation, noise suppression or any
/// `ws_vad*` turn-taking (`ws-takeover-join-profile`) rather than ignore it. So the profile is always the
/// `raw` one for the caller's origin, which carries the gate, the origin rewrite and the 16 kHz wire and
/// nothing on the uplink, whatever the bot's own media setting; and of the bot's own settings only
/// `ws_sample_rate` goes ([`join_media_flags`]). The rest is what the bot is tuned to when it takes a party.
fn join_arguments(
    whisper_to: Option<JoinParty>,
    origin: CallerOrigin,
    bot: &BotLeg,
    ws_uri: &str,
) -> serde_json::Value {
    let mut arguments = serde_json::json!({
        "ws_uri": ws_uri,
        "mode": "join",
        "profile": bot_profile(origin, BotMedia::Raw),
    });
    if let Some(party) = whisper_to {
        arguments["whisper_to"] = engine_party(party).into();
    }
    if let Some(flags) = join_media_flags(bot) {
        arguments["media_flags"] = serde_json::Value::Object(flags);
    }
    with_joined(with_resumed(arguments, bot.resumed), bot.joined.as_ref())
}

/// The bot's own audio settings a join can carry: its `ws_sample_rate`, if it sets one, and nothing else.
/// `None` when that leaves nothing, so the verb has no `media_flags` key at all.
fn join_media_flags(bot: &BotLeg) -> Option<serde_json::Map<String, serde_json::Value>> {
    let mut flags = bot.audio.media_flags()?;
    flags.retain(|setting, _| setting == "ws_sample_rate");
    (!flags.is_empty()).then_some(flags)
}

/// The `stream_stop` arguments that end a join or a whisper and nothing else: `mode` names it, so a call
/// that also carries tees and a bridge loses neither.
fn end_join_arguments() -> serde_json::Value {
    serde_json::json!({ "mode": "join" })
}

/// The `play` arguments for hold music to one party only: the endless play a queue's music is, with `party`.
fn hold_party_arguments(party: JoinParty, source: &HoldSource) -> serde_json::Value {
    let mut arguments = match source {
        HoldSource::File(path) => looping_play_arguments(path),
        HoldSource::Tone(tone) => looping_tone_arguments(tone),
    };
    arguments["party"] = engine_party(party).into();
    arguments
}

/// The `stop` arguments that stop a playback to one party only.
fn release_party_arguments(party: JoinParty) -> serde_json::Value {
    serde_json::json!({ "party": engine_party(party) })
}

/// A bot hand-over's arguments with siphon-sip's per-call `media_flags` beside the `profile`: exactly the
/// settings the bot changes from its preset (`AudioSettings::media_flags`), merged by siphon-sip over the
/// named profile for this call alone.
///
/// **A bot that changes nothing gets the arguments back untouched**, with no `media_flags` key, so its verbs
/// are byte for byte what they were before the setting existed.
///
/// **Two shapes cannot carry them, and siphon-sip refuses `media_flags` on both**: an `offer: "early"` leg,
/// whose flags travel as a profile name alone, and a `stream_start` naming no `profile`, where there is
/// nothing defined to merge over. Sending them there would fail the whole hand-over over a tuning setting,
/// so they are left off, and the warning names the bot and what it lost: the call runs the preset, which is
/// what the bot was built for before it was tuned. No hand-over this module builds has either shape today
/// (each names a profile and none offers early); this is the rule for the one that will.
fn with_media_flags(
    mut arguments: serde_json::Value,
    verb: &str,
    bot: &BotLeg,
) -> serde_json::Value {
    let Some(flags) = bot.audio.media_flags() else {
        return arguments;
    };
    let early = arguments.get("offer").and_then(serde_json::Value::as_str) == Some("early");
    let named_profile = arguments
        .get("profile")
        .is_some_and(|profile| !profile.is_null());
    if early || !named_profile {
        tracing::warn!(
            bot = bot.bot,
            verb,
            media = bot.media.as_str(),
            settings = %serde_json::Value::Object(flags),
            why = if early { "an early offer" } else { "no media profile is named" },
            "a voice bot's own audio settings cannot travel with this hand-over, so the call runs its \
             preset's: siphon-sip refuses media_flags here"
        );
        return arguments;
    }
    if let Some(object) = arguments.as_object_mut() {
        object.insert("media_flags".to_owned(), serde_json::Value::Object(flags));
    }
    arguments
}

/// The `stream_start` arguments that copy both parties' audio to the transcriber at `ws_uri`.
///
/// **Every field here is load-bearing and none of them is a default worth leaning on.**
///
/// `mode` because the same verb serves a takeover and siphon-sip refuses one that names neither; it
/// happens to default to `tee`, which is exactly the kind of default that makes a bug invisible when the
/// other mode is the one that answers the caller.
///
/// `direction: both` because a transcript of a conversation is a transcript of two people. It also
/// happens to be the engine's default, and is named for the same reason.
///
/// `channels: 2` because that is what makes a segment's speaker structural rather than a guess: the engine
/// interleaves the caller into the even samples and the callee into the odd ones, which
/// `siphon_pbx_core::ai::transcript::Speaker` reads as channel 0 and channel 1. Asking for 1 would mix
/// them to a saturating sum and throw that away.
///
/// `stream_id` because a call can carry several tees (siphon-sip 1.25.1): without a name the verb addresses
/// the call's default tee and a second copy would replace the first. The engine echoes it on the tee's own
/// `WsTeeStarted` / `WsTeeEnded`, which is how those are routed back to the copy they belong to.
///
/// No `profile` (refused on a tee by siphon-sip — it belongs to a takeover) and no `sample_rate` (the
/// call's own rate is what the audio actually contains; the engine announces whatever it settles on).
fn tee_arguments(stream_id: &str, ws_uri: &str, shape: TeeShape) -> serde_json::Value {
    let mut arguments = serde_json::json!({
        "ws_uri": ws_uri,
        "mode": "tee",
        "stream_id": stream_id,
        "direction": shape.direction.as_str(),
        "channels": shape.channels.count(),
    });
    // Only when asked for: a transcript's copy leaves the rate to the call's own, and a key the engine
    // was not meant to see is a key it may refuse.
    if let Some(sample_rate) = shape.sample_rate {
        arguments["sample_rate"] = serde_json::json!(sample_rate);
    }
    arguments
}

/// The `play` arguments for a prompt that runs until something stops it: a queue's hold music.
///
/// `repeat` is serialised from the proto crate's own [`PlayRepeat::Forever`] rather than written as the
/// `"inf"` token, so the one place the token is spelt is the contract both sides share.
fn looping_play_arguments(path: &str) -> serde_json::Value {
    let mut arguments = serde_json::json!({ "file": path });
    arguments["repeat"] = serde_json::json!(PlayRepeat::Forever);
    arguments
}

/// The `play` arguments for a tone preset that runs until something stops it: a warm transfer's ringback.
/// `tone` is where `file` is for a prompt, and `repeat` is the same endless token.
fn looping_tone_arguments(tone: &str) -> serde_json::Value {
    let mut arguments = serde_json::json!({ "tone": tone });
    arguments["repeat"] = serde_json::json!(PlayRepeat::Forever);
    arguments
}

/// Say so when the reply to an endless `play` carries a `duration_ms`: the engine armed a playback that
/// ends, which is the fault siphon-sip 1.13.0 fixed (see `play_looping`), and nothing else notices it.
fn warn_if_the_loop_ends(reply: &serde_json::Value, what: &str) {
    if let Some(duration_ms) = reply.get("duration_ms").and_then(serde_json::Value::as_u64) {
        warn!(
            duration_ms,
            "{what} was asked for on a loop and the media engine armed a playback that ends, so the \
             caller will hear it once and then silence; this siphon-sip is not constructing an endless \
             play"
        );
    }
}

/// The `dial` arguments for ringing `aors` as B-legs, for at most `timeout_ms`.
///
/// Always anchored at siphon-rtp: the phone is offered the relay's address and the transport a desk
/// phone expects rather than whatever the other leg sent. Every ring needs it. A phone answers SRTP
/// from an address on its own LAN, which another site cannot reach and a carrier cannot use, so the
/// relay has to own both sides — including between two of the organisation's own phones, which sit
/// behind different NATs as often as not. Both of the reasons this used to be conditional were
/// upstream refusals that no longer hold: siphon-rtp bridges two SDES-SRTP parties as a transcrypt
/// (0.8.0), and a dial naming a profile can fork to more than one branch (siphon-sip 1.10.0).
/// `headers` are the ones every branch carries: none for an ordinary ring, the diversion headers for a
/// divert to an extension. They go at the dial level rather than per target, because every contact of
/// the address-of-record is the same phone being forwarded the same call.
///
/// `presented` goes on each target rather than on the dial. A dial-level `from` is also recorded on the
/// call by siphon-sip, as the host later legs of that call present, and nothing clears it: a ring that
/// went unanswered would leave the organisation's domain behind for a call out placed afterwards. A
/// target's own identity is that branch's alone.
///
/// **A ring of one Microsoft Teams user alone hunts down Microsoft's proxies**, a sequential dial of one
/// target per proxy, each of which stops the dial once it has rung the user (see [`teams_target`]). Every
/// other ring is parallel, one target per person, and a Teams user in it goes through the first proxy only:
/// a parallel dial has no way to nest a sequence inside one of its targets. See
/// [`crate::control::TeamsLeg`].
#[allow(clippy::too_many_arguments)]
fn ring_arguments(
    targets: &[RingTarget],
    timeout_ms: u64,
    headers: &[(String, String)],
    presented: Option<&PresentedCaller>,
    when_answered: WhenAnswered,
    caller: CallerOrigin,
    teams_caller: bool,
) -> serde_json::Value {
    let all_browsers = !targets.is_empty()
        && targets
            .iter()
            .all(|target| matches!(target, RingTarget::Browser(_)));
    let (branches, strategy): (Vec<serde_json::Value>, &str) = match targets {
        [RingTarget::Teams(leg)] => (
            leg.hops()
                .into_iter()
                .map(|hop| teams_target(leg, hop, when_answered, caller))
                .collect(),
            "sequential",
        ),
        _ => (
            targets
                .iter()
                .map(|target| match (target, presented) {
                    (RingTarget::Aor(aor), presented) => {
                        phone_target(aor, presented, when_answered)
                    }
                    // A browser is rung as a phone is, and named its own media when the ring also reaches
                    // something that is not a browser: the dial's profile is then the phone's, and each
                    // target's own is what siphon-sip 1.15.1 applies to its leg.
                    (RingTarget::Browser(aor), presented) => {
                        let mut target = phone_target(aor, presented, when_answered);
                        if !all_browsers {
                            target["profile"] = serde_json::json!(browser_callee_profile(caller));
                        }
                        target
                    }
                    // An IMS line is shown the caller the S-CSCF asserted, which the leg carries; the
                    // organisation's SIP domain means nothing inside the IMS, so `presented` is not applied.
                    (RingTarget::Ims(leg), _) => ims_target(leg),
                    // A Teams user is shown the caller the leg carries, named at the organisation's derived
                    // trunk; the organisation's SIP domain means nothing to Microsoft either. Through the
                    // first proxy, in a ring of several people at once.
                    (RingTarget::Teams(leg), _) => {
                        teams_target(leg, leg.first_hop(), when_answered, caller)
                    }
                    // A phone on another node, through that node's siphon-sip, shown the caller exactly as a
                    // phone registered here is: the other node copies what this leg presents.
                    (RingTarget::Node(leg), presented) => {
                        node_target(leg, headers, presented, when_answered, caller, teams_caller)
                    }
                    // An Arnacon app, through siphon-sip's app listener, shown the caller as a phone is.
                    (RingTarget::App(uri), presented) => {
                        app_target(uri, presented, when_answered, caller, teams_caller)
                    }
                })
                .collect(),
            "parallel",
        ),
    };
    // siphon-sip's dial timeout is whole seconds, at least one; round up so a sub-second ring is not
    // truncated to zero.
    let timeout_secs = timeout_ms.div_ceil(1000).max(1);
    let mut arguments = serde_json::json!({
        "targets": branches,
        "strategy": strategy,
        "timeout": timeout_secs,
    });
    if let Some(profile) = ring_profile(targets, when_answered, caller) {
        arguments["profile"] = serde_json::json!(profile);
    }
    if !headers.is_empty() {
        arguments["headers"] = header_object(headers);
    }
    apply_when_answered(&mut arguments, when_answered);
    arguments
}

/// One phone registered here as a `dial` target, by its address-of-record.
///
/// **On a bridging dial (a ring after a prompt or menu, a queue's offer) the phone is offered early.**
/// siphon-sip's default for such a dial is a delayed offer, which sets the phone's media up twice: the
/// phone offers in its 2xx, the engine answers it alone on the ACK in the phone's first codec, and the
/// bridge then re-INVITEs it onto the pair's media with a new port, codec and SRTP key. Measured on a desk
/// phone that first codec was G722 while the caller had PCMA only: the phone sent G722 on until the
/// re-INVITE landed, those packets were relayed to the caller's carrier, which had never agreed to it, and
/// the caller heard nothing for the rest of the call. An early offer is allocated from the caller's media
/// under the phone's profile, so the phone answers what the bridge will carry once and is never
/// re-INVITEd. A connecting dial's legs already carry the caller's offer, and siphon-sip refuses the
/// argument on one (`requires_bridge`).
fn phone_target(
    aor: &str,
    presented: Option<&PresentedCaller>,
    when_answered: WhenAnswered,
) -> serde_json::Value {
    let mut target = serde_json::json!({ "aor": aor });
    if let Some(caller) = presented {
        target["from"] = serde_json::json!(caller.uri);
        target["from_display"] = serde_json::json!(caller.display);
    }
    if offers_early(when_answered) {
        target["offer"] = serde_json::json!("early");
    }
    target
}

/// The media profile a ring is dialled with.
///
/// A ring that reaches a phone registered here is anchored under [`siphon_pbx_core::siphon_sip::PHONE_PROFILE`],
/// as it always was: the phone is behind NAT and may want SDES-SRTP.
///
/// A ring that reaches **only IMS lines** is not anchored at all while the caller is still waiting. Both
/// parties are IMS endpoints on the same core, the media path is theirs to negotiate end to end (and the
/// IMS's own media functions sit on it already), and an anchor here would only lengthen it. Once the flow
/// has answered and anchored the caller — a prompt, a menu — a phone cannot be bridged onto that anchor
/// without a profile of its own, and an IMS leg signals an address its media really comes from with plain
/// RTP, which is the trunk profile's shape.
///
/// A Teams user is dialled with the Teams profile ([`teams_profile`]), and **names it on its own target**
/// (siphon-sip 1.15.1's per-target `profile`), so a ring can reach Teams users and desk phones at once: each
/// leg is anchored with its own target's profile, the phones with this one. A ring that reaches only Teams
/// users names the Teams profile at the dial as well, so the dial's own profile is never one no leg uses.
/// Every ring that reaches a Teams user names a profile at the dial, which matters: a connecting dial that
/// names none refuses targets that mix naming one and naming none.
fn ring_profile(
    targets: &[RingTarget],
    when_answered: WhenAnswered,
    caller: CallerOrigin,
) -> Option<&'static str> {
    use siphon_pbx_core::siphon_sip::{WHATSAPP_TO_PHONE_PROFILE, WHATSAPP_TO_TRUNK_PROFILE};
    let all = |kind: fn(&RingTarget) -> bool| !targets.is_empty() && targets.iter().all(kind);
    if all(|target| matches!(target, RingTarget::Teams(_))) {
        return Some(teams_profile(caller));
    }
    let only_ims = all(|target| matches!(target, RingTarget::Ims(_)));
    match (only_ims, when_answered) {
        // Only browsers are rung: the dial's own profile is theirs, so no target need name one.
        (false, _) if all(|target| matches!(target, RingTarget::Browser(_))) => {
            Some(browser_callee_profile(caller))
        }
        (false, _) if caller.is_browser() => {
            Some(siphon_pbx_core::siphon_sip::BROWSER_TO_PHONE_PROFILE)
        }
        // Meta's half is Opus over SDES and the phone's is what [`PHONE_PROFILE`] offers it.
        (false, _) if caller.is_whatsapp() => Some(WHATSAPP_TO_PHONE_PROFILE),
        // Another node's call: its engine is the caller's leg, a known peer that never latches.
        (false, _) if caller == CallerOrigin::ClusterNode => {
            Some(siphon_pbx_core::siphon_sip::PHONE_FROM_NODE_PROFILE)
        }
        (false, _) => Some(siphon_pbx_core::siphon_sip::PHONE_PROFILE),
        (true, WhenAnswered::ConnectTheWaitingCaller) => None,
        // An IMS leg signals an address its media really leaves, plain RTP: the carrier's shape.
        (true, _) if caller.is_whatsapp() => Some(WHATSAPP_TO_TRUNK_PROFILE),
        (true, _) => Some(siphon_pbx_core::siphon_sip::TRUNK_PROFILE),
    }
}

/// The media profile toward a browser that is rung, by who is calling it: a browser calling another is
/// WebRTC on both legs, a WhatsApp user is answered as Meta takes it, one of our phones takes the source hint
/// on its own leg, and anyone else (a carrier, a Teams user) is answered in the transport it offered.
fn browser_callee_profile(caller: CallerOrigin) -> &'static str {
    use siphon_pbx_core::siphon_sip::{
        BROWSER_TO_BROWSER_PROFILE, PHONE_TO_BROWSER_PROFILE, TO_BROWSER_FROM_NODE_PROFILE,
        TO_BROWSER_PROFILE, WHATSAPP_TO_BROWSER_PROFILE,
    };
    match caller {
        CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall => BROWSER_TO_BROWSER_PROFILE,
        CallerOrigin::WhatsApp => WHATSAPP_TO_BROWSER_PROFILE,
        CallerOrigin::RegisteredPhone => PHONE_TO_BROWSER_PROFILE,
        CallerOrigin::Elsewhere => TO_BROWSER_PROFILE,
        // Another node's engine is a known peer: its leg never latches.
        CallerOrigin::ClusterNode => TO_BROWSER_FROM_NODE_PROFILE,
    }
}

/// The media profile toward a Microsoft Teams user: SDES-SRTP toward Teams with no source hint on Teams'
/// half, the caller answered in its own transport, and the caller's half hinted only when the caller is one
/// of our phones behind NAT ([`siphon_pbx_core::siphon_sip::PHONE_TO_TEAMS_PROFILE`]). A Teams user called
/// by another Teams user takes [`siphon_pbx_core::siphon_sip::TEAMS_PROFILE`] too: both parties offer SRTP
/// and signal the address their media leaves.
fn teams_profile(caller: CallerOrigin) -> &'static str {
    use siphon_pbx_core::siphon_sip::{
        BROWSER_TO_TEAMS_PROFILE, PHONE_TO_TEAMS_PROFILE, TEAMS_PROFILE, WHATSAPP_TO_TEAMS_PROFILE,
    };
    match caller {
        CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall => BROWSER_TO_TEAMS_PROFILE,
        CallerOrigin::WhatsApp => WHATSAPP_TO_TEAMS_PROFILE,
        CallerOrigin::RegisteredPhone => PHONE_TO_TEAMS_PROFILE,
        CallerOrigin::Elsewhere | CallerOrigin::ClusterNode => TEAMS_PROFILE,
    }
}

/// One way to a Teams user, through one of Microsoft's proxies, as a `dial` target.
///
/// `to` names the Teams user's number as the called party, as a call out names its number: left out,
/// siphon-sip keeps the caller's own `To` user, which inside Teams would be an extension number of ours.
/// `contact_host` is the organisation's derived-trunk FQDN, which is how Microsoft finds the customer
/// tenant the INVITE is for. The caller is presented in `From` and asserted in `P-Asserted-Identity` with
/// the same URI: the carrier trunk is created with `-ForwardPAI $true`.
///
/// Four more things, all siphon-sip 1.15.1, all the target's own so the desk phones a ring reaches beside
/// it keep their defaults:
///
/// - `profile`, the Teams profile, whatever the dial names for the phones ([`ring_profile`]).
/// - `reroute_after_progress: false`: once this proxy has rung the user, the dial ends on whatever comes
///   next — a busy, a decline, the ring timeout — rather than moving on to the next proxy and ringing them
///   again. A proxy that never rang them still moves the dial on, which is the failover. A parallel dial
///   ignores the field; it is sent all the same, because it is a property of every route to a Teams user.
/// - `offer: "early"` on a **bridging** dial (a ring after a prompt, a queue's offer): such a dial's legs go
///   out without SDP by default, and Direct Routing "doesn't support Delayed Offer Invite (Invite without
///   SDP)". A connecting dial's legs already carry the caller's offer, and siphon-sip refuses the argument
///   on one (`requires_bridge`), so it is not sent there.
/// - `verify_server: true` when the deployment names the authority Microsoft's certificates chain to, so
///   the proxy's certificate is checked against its host on the connection opened for the leg.
fn teams_target(
    leg: &TeamsLeg,
    hop: &TeamsHop,
    when_answered: WhenAnswered,
    caller: CallerOrigin,
) -> serde_json::Value {
    let mut target = serde_json::json!({
        "uri": hop.uri,
        "to": hop.uri,
        "next_hop": hop.next_hop,
        "contact_host": leg.contact_host(),
        "profile": teams_profile(caller),
        "reroute_after_progress": false,
    });
    let identity = leg.identity();
    if let Some(from) = identity.from {
        target["from"] = serde_json::json!(from);
    }
    if let Some(display) = identity.from_display {
        target["from_display"] = serde_json::json!(display);
    }
    if let Some(asserted) = identity.p_asserted_identity {
        target["p_asserted_identity"] = serde_json::json!(asserted);
    }
    if !identity.headers.is_empty() {
        target["headers"] = header_object(&identity.headers);
    }
    if when_answered != WhenAnswered::ConnectTheWaitingCaller {
        target["offer"] = serde_json::json!("early");
    }
    if leg.verify_server() {
        target["verify_server"] = serde_json::json!(true);
    }
    target
}

/// One phone on another siphon-pbx node as a `dial` target: a `{uri}` target sent over TCP to that node's
/// siphon-sip, carrying the signed hop that tells its controller which phone to ring
/// ([`crate::control::NodeLeg`]).
///
/// - `to` is the AoR, so the phone sees itself called, not the parameter that names its node.
/// - `headers` carry the hop, and the dial's own headers beside it: a target's `headers` stand in for the
///   dial's rather than adding to them, so a divert's history would otherwise be lost on this one leg.
/// - `profile` is a carrier's, plain RTP toward the other node's engine with no source hint on its half —
///   that engine signals the address its media really leaves — and the caller's half hinted when the caller
///   is one of our phones behind NAT, exactly as for a call out ([`outbound_profile`]). The other node
///   anchors its phone under the phone profile, so each engine faces the party it knows how to treat. It is
///   named on the target, and the dial names a profile of its own whenever it holds a target like this
///   ([`ring_profile`]), which a connecting dial needs: one whose targets mix naming a profile and naming
///   none is refused when the dial names none.
/// - `contact_host` is this node's cluster address ([`crate::control::NodeLeg::contact_host`]).
/// - `offer: "early"` on a bridging dial, for the reason a Teams leg takes it: such a dial's legs go out
///   without SDP by default, and the other node answers the hop with a connecting dial whose anchor needs an
///   offer to answer.
fn node_target(
    leg: &crate::control::NodeLeg,
    headers: &[(String, String)],
    presented: Option<&PresentedCaller>,
    when_answered: WhenAnswered,
    caller: CallerOrigin,
    teams_caller: bool,
) -> serde_json::Value {
    let mut carried: Vec<(String, String)> = headers.to_vec();
    carried.push((
        siphon_pbx_core::cluster_hop::HEADER.to_owned(),
        leg.hop.clone(),
    ));
    let mut target = serde_json::json!({
        "uri": leg.uri,
        "to": leg.aor,
        "next_hop": leg.next_hop,
        "headers": header_object(&carried),
        "profile": node_profile(caller, teams_caller),
        "contact_host": leg.contact_host,
    });
    if let Some(caller) = presented {
        target["from"] = serde_json::json!(caller.uri);
        target["from_display"] = serde_json::json!(caller.display);
    }
    if offers_early(when_answered) {
        target["offer"] = serde_json::json!("early");
    }
    target
}

/// An Arnacon app as a `dial` target: `sip:<identity>@<app listener domain>`, which siphon-sip's app listener
/// takes, wakes the app for, and rings over the app's data channel.
///
/// **The leg is a hop to siphon-sip's own engine**, not to the app: the listener answers the leg's offer on
/// an engine call of its own, bound to the app's data channel, and the app negotiates WebRTC media there. So
/// the leg is offered plain RTP to a known peer, the profile a leg to another node's engine takes
/// ([`node_profile`]), whoever the caller is. A connecting dial names no `offer`, since siphon-sip settles an
/// app target's offer early itself (it cannot ring an app without the caller's media); a bridging dial
/// names it early, as for every other target.
fn app_target(
    uri: &str,
    presented: Option<&PresentedCaller>,
    when_answered: WhenAnswered,
    caller: CallerOrigin,
    teams_caller: bool,
) -> serde_json::Value {
    let mut target = serde_json::json!({
        "uri": uri,
        "to": uri,
        "profile": node_profile(caller, teams_caller),
    });
    if let Some(caller) = presented {
        target["from"] = serde_json::json!(caller.uri);
        target["from_display"] = serde_json::json!(caller.display);
    }
    if when_answered != WhenAnswered::ConnectTheWaitingCaller {
        target["offer"] = serde_json::json!("early");
    }
    target
}

/// The `answer` arguments that answer the caller with its media anchored at the engine, under `profile`,
/// with a bot as the far side when `ws_uri` names one.
///
/// Built by hand rather than through the SDK's `answer_anchored` for the one field it does not take:
/// `contact_host`, the host of the Contact the caller is shown, which a call from Microsoft Teams needs to
/// be its organisation's derived trunk (siphon-sip 1.15.0). `anchor` is named for the reason the SDK names
/// it: an argument object with no profile must still mean "through the media engine".
fn answer_arguments(
    profile: &str,
    ws_uri: Option<&str>,
    contact_host: Option<&str>,
) -> serde_json::Value {
    let mut arguments = serde_json::json!({ "anchor": true, "profile": profile });
    if let Some(ws_uri) = ws_uri {
        arguments["ws_uri"] = serde_json::json!(ws_uri);
    }
    if let Some(host) = contact_host {
        arguments["contact_host"] = serde_json::json!(host);
    }
    arguments
}

/// The `ring` arguments: a bare 180, naming the Contact host the caller is shown when it came through
/// Teams or is another node's hop, exactly as [`answer_arguments`] does for the answer that follows.
/// The `progress` arguments of a `181 Call Is Being Forwarded`: the code and its phrase, never a body
/// (it is not early media) and never a header (the caller is not told to whom).
fn forwarding_notice_arguments(contact_host: Option<&str>) -> serde_json::Value {
    let mut arguments = serde_json::json!({
        "code": 181,
        "reason": "Call Is Being Forwarded",
    });
    if let Some(host) = contact_host {
        arguments["contact_host"] = serde_json::json!(host);
    }
    arguments
}

fn ring_verb_arguments(contact_host: Option<&str>) -> serde_json::Value {
    let mut arguments = serde_json::json!({});
    if let Some(host) = contact_host {
        arguments["contact_host"] = serde_json::json!(host);
    }
    arguments
}

/// Name the Contact host the caller is shown on a dial placed for it, when it came through Teams: the
/// 18x and 2xx a connecting dial relays to it, and the re-INVITE a bridging one sends it.
/// `caller_contact_host` rather than `contact_host`, which on a dial's target means the leg it places.
fn present_to_the_caller(arguments: &mut serde_json::Value, contact_host: Option<&str>) {
    if let Some(host) = contact_host {
        arguments["caller_contact_host"] = serde_json::json!(host);
    }
}

/// One IMS leg as a `dial` or `route` target: its Request-URI, the route set it is sent through (siphon-sip
/// the `route` a `{uri}` target takes), and the identity and headers it carries.
fn ims_target(leg: &ImsLeg) -> serde_json::Value {
    let mut target = serde_json::json!({
        "uri": leg.uri,
        "route": leg.route,
    });
    if let Some(identity) = &leg.p_asserted_identity {
        target["p_asserted_identity"] = serde_json::json!(identity);
    }
    // The target's own `from` pins its host (siphon-sip's From rewrite would put this server's in).
    if let Some(from) = &leg.from {
        target["from"] = serde_json::json!(from);
    }
    if !leg.headers.is_empty() {
        target["headers"] = header_object(&leg.headers);
    }
    target
}

/// The `route` arguments that hand a call back to the S-CSCF unchanged.
///
/// The asserted identity rides the target's headers rather than a typed field, because `route` takes
/// none: the B-leg's header policy strips the `P-*` the S-CSCF sent, and a header a route target names is
/// injected after it.
fn continue_arguments(onward: &ImsLeg) -> serde_json::Value {
    let mut headers = onward.headers.clone();
    if let Some(identity) = &onward.p_asserted_identity {
        headers.push(("P-Asserted-Identity".to_owned(), format!("<{identity}>")));
    }
    let mut target = serde_json::json!({
        "uri": onward.uri,
        "route": onward.route,
    });
    if !headers.is_empty() {
        target["headers"] = header_object(&headers);
    }
    serde_json::json!({ "targets": [target], "strategy": "sequential" })
}

/// Say how the answer reaches the caller, on a dial of either kind.
///
/// A connecting dial names neither field. `connect` is the verb's own default, and `ringback` on a
/// connecting dial is refused `bad_request` — rightly, because the caller is not answered and what it
/// hears is the callee's own ringback, relayed.
///
/// A bridging dial asks for the ringback by `true` rather than by naming a preset. The caller **has** been
/// answered, so from the end of the prompt until a phone picks up it would otherwise hear nothing at all,
/// which reads as a dead call and gets hung up on. Which cadence a country expects is not a decision to
/// make here with nothing to read it from, so `true` takes whichever preset siphon-sip ships as its
/// default.
///
/// **A queue's offer names `false`, and naming it is not the same as leaving it out.** siphon-sip plays
/// its default ringback on any bridging dial whose `ringback` is absent, so silence has to be asked for:
/// a queued caller already has the queue's hold music on that anchor, and a ringback started over it
/// supersedes the music for the ring and leaves nothing playing afterwards. `false` is refused on a
/// connecting dial, which is why it rides a case of its own rather than a flag on both.
fn apply_when_answered(arguments: &mut serde_json::Value, when_answered: WhenAnswered) {
    match when_answered {
        WhenAnswered::ConnectTheWaitingCaller => {}
        WhenAnswered::BridgeOntoTheCallersAnchor => {
            arguments["on_answer"] = serde_json::json!("bridge");
            arguments["ringback"] = serde_json::json!(true);
        }
        WhenAnswered::BridgeWithoutARingback => {
            arguments["on_answer"] = serde_json::json!("bridge");
            arguments["ringback"] = serde_json::json!(false);
        }
        WhenAnswered::BridgeOntoARelayingCaller => {
            arguments["on_answer"] = serde_json::json!("bridge");
            arguments["ringback"] = serde_json::json!(true);
        }
    }
}

/// Whether a phone's or another node's leg of this dial is offered early: on a bridging dial, unless the
/// caller still relays to another party since an earlier bridge, whose session siphon-sip cannot make an
/// early offer from (see [`WhenAnswered::BridgeOntoARelayingCaller`]).
fn offers_early(when_answered: WhenAnswered) -> bool {
    matches!(
        when_answered,
        WhenAnswered::BridgeOntoTheCallersAnchor | WhenAnswered::BridgeWithoutARingback
    )
}

/// Headers as the control plane takes them: an object of strings.
///
/// One value per name, which is the whole shape available: siphon-sip reads the object into a string
/// map and writes each header with `set`, which replaces rather than appends, so a header needing
/// several values carries them comma-separated in the one string it is given. That is what
/// [`crate::diversion`] builds, and why it builds a list rather than several headers.
fn header_object(headers: &[(String, String)]) -> serde_json::Value {
    serde_json::Value::Object(
        headers
            .iter()
            .map(|(name, value)| (name.clone(), serde_json::Value::String(value.clone())))
            .collect(),
    )
}

/// The `dial` arguments for placing a call out through `legs`, trying them in order.
///
/// Sequential, not parallel: the trunks are a fallback list, and ringing a carrier on every one of
/// them at once would place the same call several times over.
///
/// Each branch carries its own identity rather than the dial carrying one, because the identity a
/// carrier accepts belongs to that carrier: a hunt down two trunks presents a different `From` on
/// each, and presenting the wrong one leaves the carrier challenging the INVITE however correct the
/// digest is. siphon-sip resolves a target's identity against the dial's field by field, and injects
/// the asserted identity after the header policy, so a preset that strips `P-*` cannot drop it.
/// The media profile a transfer to an extension of the organisation is dialled with: the phone's own, and
/// Meta's half toward the phone when the party that stays is a WhatsApp caller, so the engine transcodes its
/// Opus for the new phone and the transfer never asks Meta to renegotiate anything.
///
/// **An extension registered only from browsers is dialled the browser's media form**
/// ([`browser_callee_profile`], the one a ring to it takes), because a browser answers only DTLS-SRTP with
/// ICE and the phone profile offers neither. A transfer has the one target, so there is no mixed fork to
/// split. The party that stays picks the variant as it does for a ring, so a WhatsApp caller handed to a
/// browser gets `WHATSAPP_TO_BROWSER_PROFILE`: Meta's Opus over SDES on its half, DTLS-SRTP and ICE on the
/// browser's, the engine transcoding between them.
fn transfer_to_phone_profile(survivor: CallerOrigin, browser_only: bool) -> &'static str {
    if browser_only {
        browser_callee_profile(survivor)
    } else if survivor.is_whatsapp() {
        siphon_pbx_core::siphon_sip::WHATSAPP_TO_PHONE_PROFILE
    } else {
        siphon_pbx_core::siphon_sip::PHONE_PROFILE
    }
}

/// The media profile a call out is dialled with: one axis per party.
///
/// **The two inputs are independent, and keeping them that way is the whole point.** The carrier's half
/// comes from the trunk the call leaves through (`trunks::TrunkMedia` resolved against its signalling
/// transport); the caller's half comes from who is calling. Before this, one `match` on the caller chose
/// the whole profile, so a carrier's media transport was decided by whether the caller happened to sit
/// behind NAT — a side effect, and the kind that is invisible until a carrier that wants something else
/// turns up.
///
/// A phone of ours is behind NAT and its `c=` is its LAN address, so its leg has to be gated on the
/// address its signalling came from or the relay refuses everything it sends. A caller that is not one of
/// our phones signals an address its media really leaves, and gating that on its signalling address would
/// substitute a guess for a fact.
///
/// **A caller that came through Microsoft Teams is a third axis value**, although its origin is
/// `Elsewhere`: every carrier profile answers its caller plain RTP, which Teams refuses, so Teams is
/// answered in the transport it offered (SDES-SRTP) instead. Through a plain carrier that is
/// [`siphon_pbx_core::siphon_sip::TEAMS_TO_TRUNK_PROFILE`]; through one that takes SRTP it is
/// [`siphon_pbx_core::siphon_sip::TEAMS_PROFILE`], which is that shape field for field.
///
/// **A WhatsApp caller is answered as Meta takes it** (SDES-SRTP with Opus, the engine transcoding toward
/// the carrier's G.711), so it has a pair of its own beside the browser's.
fn outbound_profile(
    caller: CallerOrigin,
    carrier: trunks::CarrierMedia,
    teams_caller: bool,
) -> &'static str {
    use siphon_pbx_core::siphon_sip::{
        BROWSER_TO_TRUNK_PROFILE, BROWSER_TO_TRUNK_SRTP_PROFILE, PHONE_TO_TRUNK_PROFILE,
        PHONE_TO_TRUNK_SRTP_PROFILE, TEAMS_PROFILE, TEAMS_TO_TRUNK_PROFILE,
        TRUNK_FROM_NODE_PROFILE, TRUNK_PROFILE, TRUNK_SRTP_FROM_NODE_PROFILE, TRUNK_SRTP_PROFILE,
        WHATSAPP_TO_TRUNK_PROFILE,
    };
    match (teams_caller, caller, carrier) {
        (true, _, trunks::CarrierMedia::Plain) => TEAMS_TO_TRUNK_PROFILE,
        (true, _, trunks::CarrierMedia::Srtp) => TEAMS_PROFILE,
        (false, CallerOrigin::RegisteredPhone, trunks::CarrierMedia::Plain) => {
            PHONE_TO_TRUNK_PROFILE
        }
        (false, CallerOrigin::RegisteredPhone, trunks::CarrierMedia::Srtp) => {
            PHONE_TO_TRUNK_SRTP_PROFILE
        }
        (
            false,
            CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall,
            trunks::CarrierMedia::Plain,
        ) => BROWSER_TO_TRUNK_PROFILE,
        (
            false,
            CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall,
            trunks::CarrierMedia::Srtp,
        ) => BROWSER_TO_TRUNK_SRTP_PROFILE,
        // Only the hop to a phone on another node reaches here for a WhatsApp caller, which faces plain
        // RTP; a leg to a carrier is refused before any profile is chosen ([`refuse_a_breakout`]).
        (false, CallerOrigin::WhatsApp, _) => WHATSAPP_TO_TRUNK_PROFILE,
        (false, CallerOrigin::Elsewhere, trunks::CarrierMedia::Plain) => TRUNK_PROFILE,
        (false, CallerOrigin::Elsewhere, trunks::CarrierMedia::Srtp) => TRUNK_SRTP_PROFILE,
        // Another node's call placed out through a trunk this node owns: its engine is the caller's leg.
        (false, CallerOrigin::ClusterNode, trunks::CarrierMedia::Plain) => TRUNK_FROM_NODE_PROFILE,
        (false, CallerOrigin::ClusterNode, trunks::CarrierMedia::Srtp) => {
            TRUNK_SRTP_FROM_NODE_PROFILE
        }
    }
}

/// The profile a leg dialled **to another node** (a phone held there, or the trunk it owns) is offered with:
/// [`outbound_profile`]'s plain-RTP answer for this caller, in its twin that flags the hop leg `asymmetric`
/// (`siphon_pbx_core::siphon_sip::TO_NODE_TWINS`). The hop peer is a known node, so its leg is gated on the
/// signalled address and never latches onto a media source, which is what a re-offer used to strand.
fn node_profile(caller: CallerOrigin, teams_caller: bool) -> &'static str {
    use siphon_pbx_core::siphon_sip::{
        BROWSER_TO_TRUNK_TO_NODE_PROFILE, PHONE_TO_TRUNK_TO_NODE_PROFILE,
        TEAMS_TO_TRUNK_TO_NODE_PROFILE, TRUNK_TO_NODE_PROFILE, WHATSAPP_TO_TRUNK_TO_NODE_PROFILE,
    };
    match (teams_caller, caller) {
        (true, _) => TEAMS_TO_TRUNK_TO_NODE_PROFILE,
        (false, CallerOrigin::RegisteredPhone) => PHONE_TO_TRUNK_TO_NODE_PROFILE,
        (false, CallerOrigin::RegisteredBrowser | CallerOrigin::WebCall) => {
            BROWSER_TO_TRUNK_TO_NODE_PROFILE
        }
        (false, CallerOrigin::WhatsApp) => WHATSAPP_TO_TRUNK_TO_NODE_PROFILE,
        (false, CallerOrigin::Elsewhere | CallerOrigin::ClusterNode) => TRUNK_TO_NODE_PROFILE,
    }
}

/// What the carrier side of this dial takes, across the trunks it may hunt down.
///
/// **A dial names one profile for the whole hunt.** Until siphon-sip 1.15.1 the control plane's `dial`
/// had no per-target profile (filed upstream as R5). 1.15.1 added one (`profile` on a `dial` target), but
/// this release does not send it yet, so a hunt down two trunks that want *different* media still cannot
/// offer each what it wants, and this takes the first trunk's answer. A shim here that re-dialled per
/// trunk would turn one call into several and is not worth the cost of the thing it papers over.
///
/// The divergence is logged rather than passed over in silence: it is a configuration an operator can
/// fix (by splitting the flow, or by settling the two trunks on one setting), and a carrier being offered
/// the wrong transport fails as audio that does not arrive, which is the worst thing to have to guess at.
fn carrier_media_of(legs: &[OutboundLeg]) -> trunks::CarrierMedia {
    // A leg to the node that owns its trunk names a profile of its own, so it has no say here.
    let legs: Vec<&OutboundLeg> = legs.iter().filter(|leg| leg.relay.is_none()).collect();
    let Some(first) = legs.first() else {
        // No legs is refused before this by the caller of `outbound_arguments`; plain RTP is what every
        // carrier leg took before this was a setting, so it is the answer that changes nothing.
        return trunks::CarrierMedia::Plain;
    };
    if let Some(other) = legs
        .iter()
        .find(|leg| leg.carrier_media != first.carrier_media)
    {
        warn!(
            chosen = ?first.carrier_media,
            ignored = ?other.carrier_media,
            legs = legs.len(),
            "this call out hunts down trunks that want different media, and a dial names one profile \
             for the whole hunt: every branch is offered the first trunk's media. Settle the trunks on \
             one media setting, or give them flows of their own."
        );
    }
    first.carrier_media
}

/// A WhatsApp caller's call is not placed to a carrier, whatever built the legs. The relay legs of a hunt
/// that leaves from another node are carrier calls as well, so they are no exception.
fn refuse_a_breakout(caller: CallerOrigin, legs: &[OutboundLeg]) -> Result<(), VerbError> {
    if caller.may_leave_through_an_outside_line() || legs.is_empty() {
        return Ok(());
    }
    tracing::error!(
        legs = legs.len(),
        "{}; refusing the dial rather than choosing media for it",
        crate::control::WHATSAPP_NO_BREAKOUT
    );
    Err(VerbError::Refused {
        code: "whatsapp_no_breakout".to_owned(),
        message: crate::control::WHATSAPP_NO_BREAKOUT.to_owned(),
    })
}

/// The profile the whole dial is offered under: a dial to WhatsApp has its own, by the caller's media, and
/// every other dial is chosen by the caller and the carrier as it always was.
fn dial_profile_name(
    legs: &[OutboundLeg],
    caller: CallerOrigin,
    teams_caller: bool,
) -> &'static str {
    match crate::whatsapp_dial::is_a_dial_to_whatsapp(legs)
        .then(|| crate::whatsapp_dial::profile(caller))
        .flatten()
    {
        Some(profile) => profile,
        None => outbound_profile(caller, carrier_media_of(legs), teams_caller),
    }
}

fn outbound_arguments(
    legs: &[OutboundLeg],
    caller: CallerOrigin,
    teams_caller: bool,
    timeout_ms: u64,
    when_answered: WhenAnswered,
) -> serde_json::Value {
    let targets: Vec<serde_json::Value> = legs
        .iter()
        .map(|leg| {
            // `to` names the number the branch is sent to. Without it siphon-sip keeps the caller's own
            // `To` user and swaps in only the carrier's host, so a number the flow rewrote (a national
            // `0…` sent as `+32…`) reached the carrier as what the caller dialled, and a carrier that
            // routes on `To` routed that instead.
            let mut target = serde_json::json!({
                "uri": leg.uri,
                "to": leg.uri,
                "headers": header_object(&leg.headers),
            });
            // A WhatsApp leg goes through its static group, which siphon-sip refuses a `next_hop` beside.
            if !leg.whatsapp {
                target["next_hop"] = serde_json::json!(leg.next_hop);
            }
            // A leg to the node that owns its trunk faces that node's engine, plain RTP, and presents this
            // node's cluster address as its Contact host, exactly as a phone rung on another node does
            // ([`node_target`]). Its profile is its own, so a hunt that also leaves from here offers each
            // carrier what its trunk wants.
            if let Some(relay) = &leg.relay {
                target["profile"] = serde_json::json!(node_profile(caller, teams_caller));
                target["contact_host"] = serde_json::json!(relay.contact_host);
            }
            for (field, value) in [
                ("from", leg.from.as_ref()),
                ("p_asserted_identity", leg.p_asserted_identity.as_ref()),
            ] {
                if let Some(value) = value {
                    target[field] = serde_json::json!(value);
                }
            }
            // The trunk's own account, so siphon-sip never answers this carrier's challenge with another
            // trunk's that shares its host.
            if let Some(credentials) = leg.credentials_object() {
                target["credentials"] = credentials;
            }
            crate::whatsapp_dial::extend_target(&mut target, leg, caller);
            target
        })
        .collect();
    let mut arguments = serde_json::json!({
        "targets": targets,
        "strategy": "sequential",
        "timeout": timeout_ms.div_ceil(1000).max(1),
        // Without a profile the phone's own SDP goes out untouched: its crypto lines and its private
        // connection address, neither of which a carrier can use.
        "profile": dial_profile_name(legs, caller, teams_caller),
    });
    apply_when_answered(&mut arguments, when_answered);
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::model::{ListenChannels, ListenDirection};

    /// A transcript's copy is on the wire exactly as it always was: both parties on a channel each, and no
    /// `sample_rate` key, so the rate stays the call's own.
    #[test]
    fn a_transcripts_tee_asks_for_both_parties_in_stereo_and_names_no_rate() {
        assert_eq!(
            tee_arguments(
                "pbx-transcript",
                "wss://t.example.invalid/c",
                TeeShape::transcript()
            ),
            serde_json::json!({
                "ws_uri": "wss://t.example.invalid/c",
                "mode": "tee",
                "stream_id": "pbx-transcript",
                "direction": "both",
                "channels": 2,
            })
        );
    }

    /// A listener's copy carries every setting of its step, and the tokens are ones the control client's
    /// own parsers (the server side's vocabulary) accept: a spelling of ours that they did not know would
    /// be refused by siphon-sip with `bad_request` and the step would take `failed` on every call.
    #[test]
    fn a_listeners_tee_carries_direction_channels_and_rate_in_the_clients_own_vocabulary() {
        for (direction, channels, sample_rate) in [
            (ListenDirection::Caller, ListenChannels::Mono, 8_000),
            (ListenDirection::Callee, ListenChannels::Mono, 24_000),
            (ListenDirection::Both, ListenChannels::Stereo, 48_000),
        ] {
            let arguments = tee_arguments(
                "pbx-listen",
                "wss://l.example.invalid/c",
                TeeShape {
                    direction,
                    channels,
                    sample_rate: Some(sample_rate),
                },
            );
            assert_eq!(arguments["mode"], "tee");
            assert_eq!(arguments["stream_id"], "pbx-listen");
            assert_eq!(arguments["sample_rate"], sample_rate);
            let named = arguments["direction"].as_str().expect("a direction");
            assert!(
                siphon_control_client::StreamDirection::from_name(named).is_some(),
                "{named}"
            );
            assert_eq!(named, direction.as_str());
            let count = u8::try_from(arguments["channels"].as_u64().expect("a count"))
                .expect("a small count");
            assert!(
                siphon_control_client::StreamChannels::from_count(count).is_some(),
                "{count}"
            );
            assert_eq!(count, channels.count());
        }
    }

    use siphon_pbx_core::siphon_sip::{
        PHONE_VOICE_BOT_BOT_TURNS_PROFILE, PHONE_VOICE_BOT_PROFILE, PHONE_VOICE_BOT_RAW_PROFILE,
        VOICE_BOT_BOT_TURNS_PROFILE, VOICE_BOT_PROFILE, VOICE_BOT_RAW_PROFILE,
    };

    fn aor(text: &str) -> RingTarget {
        RingTarget::Aor(text.to_owned())
    }

    #[test]
    fn a_stasis_end_for_a_bye_names_the_party_that_sent_it() {
        // The payloads siphon-sip documents for its control plane: `{reason: "bye", initiator}`.
        let caller = StasisEnd::read(&serde_json::json!({"reason": "bye", "initiator": "caller"}));
        assert_eq!(caller.reason, "bye");
        assert_eq!(caller.initiator, Some(crate::actor::HangupParty::Caller));
        assert_eq!(caller.code, None);
        let callee = StasisEnd::read(&serde_json::json!({"reason": "bye", "initiator": "callee"}));
        assert_eq!(callee.initiator, Some(crate::actor::HangupParty::Callee));
    }

    #[test]
    fn a_stasis_end_from_an_older_siphon_sip_names_no_party_and_a_refusal_carries_its_status() {
        let older = StasisEnd::read(&serde_json::json!({"reason": "bye"}));
        assert_eq!(older.initiator, None);
        let refused = StasisEnd::read(
            &serde_json::json!({"reason": "rejected", "code": 486, "response": "Busy Here"}),
        );
        assert_eq!((refused.code, refused.initiator), (Some(486), None));
        let unknown = StasisEnd::read(&serde_json::json!({"initiator": "somebody"}));
        assert_eq!(
            (unknown.reason.as_str(), unknown.initiator),
            ("unknown", None)
        );
    }

    #[test]
    fn a_stasis_end_status_outside_the_sip_range_is_no_status() {
        for code in [0, 99, 700, 70_000] {
            let end = StasisEnd::read(&serde_json::json!({"reason": "rejected", "code": code}));
            assert_eq!(end.code, None, "{code}");
        }
        let end = StasisEnd::read(&serde_json::json!({"reason": "rejected", "code": 699}));
        assert_eq!(end.code, Some(699));
    }

    #[test]
    fn a_recorded_call_asks_for_both_directions_as_stereo_ogg_opus() {
        let arguments = record_start_arguments("/recordings/abc.opus", 3_600, RecordingKind::Call);
        assert_eq!(
            arguments,
            serde_json::json!({
                "format": "ogg_opus", "direction": "both", "channels": "stereo",
                "path": "/recordings/abc.opus", "max_duration_ms": 3_600_000u64,
            })
        );
    }

    /// THE POSITIVE CONTROL: a voicemail message is asked for exactly as it was, so the stereo request
    /// above is what the kind decided and not something every recording now gets.
    #[test]
    fn a_voicemail_message_is_still_asked_for_as_mono_wav_from_the_caller_alone() {
        let arguments = record_start_arguments("/recordings/abc.wav", 120, RecordingKind::Message);
        assert_eq!(
            arguments,
            serde_json::json!({
                "direction": "ingress", "channels": "mono",
                "path": "/recordings/abc.wav", "max_duration_ms": 120_000u64,
            })
        );
        assert!(arguments.get("format").is_none());
    }

    #[test]
    fn the_file_extension_follows_the_format_the_engine_is_asked_for() {
        assert_eq!(RecordingKind::Call.extension(), "opus");
        assert_eq!(RecordingKind::Message.extension(), "wav");
    }

    /// A leg to the node that owns its trunk names its own profile, plain RTP toward that node's engine,
    /// and this node's cluster address as its Contact host, while a leg leaving from here beside it keeps
    /// the dial's profile, chosen from its own carrier alone.
    #[test]
    fn a_leg_to_a_trunks_owner_faces_that_nodes_engine_and_presents_this_nodes_cluster_address() {
        let relayed = OutboundLeg {
            credentials: None,
            carrier_media: trunks::CarrierMedia::Plain,
            uri: "sip:+15550100@carrier.test".to_owned(),
            next_hop: "sip:198.51.100.2:5060;transport=tcp".to_owned(),
            from: Some("sip:account@carrier.test".to_owned()),
            p_asserted_identity: None,
            headers: vec![(
                siphon_pbx_core::cluster_hop::HEADER.to_owned(),
                "v1;signed".to_owned(),
            )],
            relay: Some(crate::control::NodeRelay {
                node: "node-a".to_owned(),
                contact_host: "198.51.100.3".to_owned(),
            }),
            whatsapp: false,
        };
        let here = OutboundLeg {
            credentials: None,
            carrier_media: trunks::CarrierMedia::Srtp,
            uri: "sip:+15550100@other.test".to_owned(),
            next_hop: "sip:other.test:5061;transport=tls".to_owned(),
            from: None,
            p_asserted_identity: None,
            headers: Vec::new(),
            relay: None,
            whatsapp: false,
        };
        let arguments = outbound_arguments(
            &[relayed, here],
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        let relayed = &arguments["targets"][0];
        assert_eq!(relayed["next_hop"], "sip:198.51.100.2:5060;transport=tcp");
        assert_eq!(relayed["uri"], "sip:+15550100@carrier.test");
        assert_eq!(relayed["contact_host"], "198.51.100.3");
        assert_eq!(
            relayed["profile"],
            siphon_pbx_core::siphon_sip::PHONE_TO_TRUNK_TO_NODE_PROFILE
        );
        assert_eq!(
            relayed["headers"][siphon_pbx_core::cluster_hop::HEADER],
            "v1;signed"
        );
        let here = &arguments["targets"][1];
        assert!(here.get("contact_host").is_none(), "{here}");
        assert!(here.get("profile").is_none(), "{here}");
        // The dial's own profile is the leg leaving from here's carrier's: the relayed leg has no say in it.
        assert_eq!(
            arguments["profile"],
            siphon_pbx_core::siphon_sip::PHONE_TO_TRUNK_SRTP_PROFILE
        );
    }

    #[test]
    fn a_dial_to_whatsapp_goes_through_the_group_barred_with_credentials_and_its_own_profile() {
        let leg = crate::whatsapp_dial::whatsapp_leg(
            crate::resolve::WhatsAppRoute {
                proxy_host: "wa.meta.vc".to_owned(),
                credentials: siphon_pbx_core::trunks::DigestAccount {
                    username: "+15550123".to_owned(),
                    password: "pw-1".to_owned(),
                    realm: None,
                },
            },
            "+15550123",
            "+15550100",
        );
        let arguments = outbound_arguments(
            std::slice::from_ref(&leg),
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        let target = &arguments["targets"][0];
        assert_eq!(target["gateway_group"], "whatsapp");
        assert!(target.get("next_hop").is_none(), "{target}");
        assert_eq!(target["uri"], "sip:+15550100@wa.meta.vc");
        assert_eq!(target["session_modification"], "barred");
        assert_eq!(target["credentials"]["username"], "+15550123");
        assert_eq!(target["credentials"]["password"], "pw-1");
        assert_eq!(
            target["profile"],
            siphon_pbx_core::siphon_sip::PHONE_TO_WHATSAPP_PROFILE
        );
        assert_eq!(
            arguments["profile"],
            siphon_pbx_core::siphon_sip::PHONE_TO_WHATSAPP_PROFILE
        );
        // The control: a carrier leg carries neither barring nor credentials.
        let carrier = OutboundLeg {
            whatsapp: false,
            credentials: None,
            ..leg
        };
        let plain = outbound_arguments(
            &[carrier],
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        assert!(plain["targets"][0].get("credentials").is_none());
        assert!(plain["targets"][0].get("session_modification").is_none());
    }

    #[test]
    fn a_call_out_presents_the_trunks_own_identity_as_its_from() {
        // The carrier looks its account up by the From user. Left to the framework that is the
        // extension, which matches no account, so the INVITE is challenged for ever.
        let arguments = outbound_arguments(
            &[OutboundLeg {
                credentials: None,
                carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
                relay: None,
                uri: "sip:+15550100@carrier.test".to_owned(),
                next_hop: "sip:carrier.test:5060;transport=udp".to_owned(),
                from: Some("sip:account@carrier.test".to_owned()),
                p_asserted_identity: Some("sip:+15550123@carrier.test".to_owned()),
                headers: Vec::new(),
                whatsapp: false,
            }],
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        let target = &arguments["targets"][0];
        assert_eq!(target["from"], "sip:account@carrier.test");
        assert_eq!(target["p_asserted_identity"], "sip:+15550123@carrier.test");
        assert_eq!(arguments["strategy"], "sequential");
    }

    #[test]
    fn each_branch_of_a_call_out_names_the_number_it_is_sent_to_as_its_to() {
        // The caller dialled 0…; the flow sends it as E.164. Each branch's To must carry the rewritten
        // number, or a carrier routing on To is handed the national form the trunk was told to avoid.
        let leg = |host: &str| OutboundLeg {
            credentials: None,
            carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
            relay: None,
            uri: format!("sip:+15550100@{host}"),
            next_hop: format!("sip:{host}:5060;transport=udp"),
            from: None,
            p_asserted_identity: None,
            headers: Vec::new(),
            whatsapp: false,
        };
        let arguments = outbound_arguments(
            &[leg("carrier.test"), leg("backup.test")],
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        assert_eq!(arguments["targets"][0]["to"], "sip:+15550100@carrier.test");
        assert_eq!(arguments["targets"][1]["to"], "sip:+15550100@backup.test");
    }

    #[test]
    fn a_bot_given_an_already_answered_leg_is_handed_the_same_profile_as_one_that_answers() {
        // R14, from our side. A runtime attach used to carry no profile at all, so a bot reached behind a
        // greeting ran at the leg's own narrowband rate with the canceller, the detector and barge-in off,
        // while the same bot named at answer time got all of them. The whole fix is this one key, so this
        // test exists to fail the moment it stops being sent.
        for media in BotMedia::ALL {
            for caller in [CallerOrigin::RegisteredPhone, CallerOrigin::Elsewhere] {
                let arguments = bot_bridge_arguments(caller, media, "wss://bot.test/call/abc");
                assert_eq!(arguments["ws_uri"], "wss://bot.test/call/abc");
                assert_eq!(arguments["mode"], "bridge");
                // The point of the test: the attach names exactly what the answer path names, by the same
                // rule. Compared against `bot_profile` rather than against a literal, so the two cannot be
                // changed apart — which is the failure this guards, not a particular spelling.
                assert_eq!(
                    arguments["profile"],
                    serde_json::json!(bot_profile(caller, media)),
                    "the attach named a different profile from the answer for {caller:?} {media:?}"
                );
            }
        }
        // And the split itself is real rather than one name twice, so the assertion above is not vacuous.
        assert_ne!(
            bot_bridge_arguments(
                CallerOrigin::RegisteredPhone,
                BotMedia::EngineTurns,
                "wss://x"
            )["profile"],
            bot_bridge_arguments(CallerOrigin::Elsewhere, BotMedia::EngineTurns, "wss://x")["profile"]
        );
        // Named against the rendered constants as well, because that is the link siphon-sip checks: it
        // refuses a `profile` no rendered profile has, so a name that drifted from the renderer's would fail
        // every attach on the wire rather than quietly falling back.
        assert_eq!(
            bot_bridge_arguments(CallerOrigin::RegisteredPhone, BotMedia::BotTurns, "wss://x")["profile"],
            serde_json::json!(PHONE_VOICE_BOT_BOT_TURNS_PROFILE)
        );
        assert_eq!(
            bot_bridge_arguments(CallerOrigin::Elsewhere, BotMedia::EngineTurns, "wss://x")["profile"],
            serde_json::json!(VOICE_BOT_PROFILE)
        );
    }

    #[test]
    fn a_call_out_from_one_of_our_phones_anchors_the_callers_leg_for_a_phone_behind_nat() {
        // The one-way-audio fault. A dial anchors both legs under the one profile it names, so naming
        // the profile that describes only the carrier gated the caller's leg on the private address its
        // phone signalled — and the relay refused every packet that phone sent. The called party heard
        // silence for the whole call while the SDP, the ladder and every other counter read healthy.
        let leg = OutboundLeg {
            credentials: None,
            carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
            relay: None,
            uri: "sip:+15550100@carrier.test".to_owned(),
            next_hop: "sip:carrier.test:5060;transport=udp".to_owned(),
            from: Some("sip:account@carrier.test".to_owned()),
            p_asserted_identity: None,
            headers: Vec::new(),
            whatsapp: false,
        };
        let legs = [leg];
        assert_eq!(
            outbound_arguments(
                &legs,
                CallerOrigin::RegisteredPhone,
                false,
                30_000,
                WhenAnswered::ConnectTheWaitingCaller,
            )["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::PHONE_TO_TRUNK_PROFILE),
            "a phone of ours is behind NAT, so its own leg is gated on where its signalling came from"
        );
        // A carrier's call that a flow forwards back out is the other shape: it signals an address its
        // media really leaves, so it keeps the gate that address earns.
        assert_eq!(
            outbound_arguments(
                &legs,
                CallerOrigin::Elsewhere,
                false,
                30_000,
                WhenAnswered::ConnectTheWaitingCaller,
            )["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::TRUNK_PROFILE)
        );
    }

    /// A leg toward a carrier that takes `carrier_media`.
    fn carrier_leg(carrier_media: trunks::CarrierMedia) -> OutboundLeg {
        OutboundLeg {
            credentials: None,
            uri: "sip:+15550100@carrier.test".to_owned(),
            next_hop: "sip:carrier.test:5060;transport=udp".to_owned(),
            from: Some("sip:account@carrier.test".to_owned()),
            p_asserted_identity: None,
            headers: Vec::new(),
            carrier_media,
            relay: None,
            whatsapp: false,
        }
    }

    #[test]
    fn the_carriers_media_comes_from_its_trunk_and_the_callers_from_the_caller() {
        // The whole point of the change: two independent questions, two axes. Every combination is
        // named, because the fault this replaced was one `match` on the caller deciding both — a
        // carrier's transport fell out of whether the caller happened to be behind NAT.
        use siphon_pbx_core::siphon_sip::{
            PHONE_TO_TRUNK_PROFILE, PHONE_TO_TRUNK_SRTP_PROFILE, TRUNK_PROFILE, TRUNK_SRTP_PROFILE,
        };
        for (caller, carrier, expected) in [
            (
                CallerOrigin::RegisteredPhone,
                trunks::CarrierMedia::Plain,
                PHONE_TO_TRUNK_PROFILE,
            ),
            (
                CallerOrigin::RegisteredPhone,
                trunks::CarrierMedia::Srtp,
                PHONE_TO_TRUNK_SRTP_PROFILE,
            ),
            (
                CallerOrigin::Elsewhere,
                trunks::CarrierMedia::Plain,
                TRUNK_PROFILE,
            ),
            (
                CallerOrigin::Elsewhere,
                trunks::CarrierMedia::Srtp,
                TRUNK_SRTP_PROFILE,
            ),
        ] {
            assert_eq!(
                outbound_arguments(
                    &[carrier_leg(carrier)],
                    caller,
                    false,
                    30_000,
                    WhenAnswered::ConnectTheWaitingCaller,
                )["profile"],
                serde_json::json!(expected),
                "{caller:?} calling a carrier that takes {carrier:?}"
            );
        }
        // And the non-vacuity this table needs: the four answers are four *different* profiles. A
        // selection test whose expectations collapsed onto one name would pass whichever profile the
        // code chose, which is the placebo shape — so changing one axis has to change the answer.
        let profile = |caller, carrier| {
            outbound_arguments(
                &[carrier_leg(carrier)],
                caller,
                false,
                30_000,
                WhenAnswered::ConnectTheWaitingCaller,
            )["profile"]
                .clone()
        };
        let all = [
            profile(CallerOrigin::RegisteredPhone, trunks::CarrierMedia::Plain),
            profile(CallerOrigin::RegisteredPhone, trunks::CarrierMedia::Srtp),
            profile(CallerOrigin::Elsewhere, trunks::CarrierMedia::Plain),
            profile(CallerOrigin::Elsewhere, trunks::CarrierMedia::Srtp),
        ];
        let mut distinct: Vec<_> = all.iter().map(|value| value.to_string()).collect();
        distinct.sort();
        distinct.dedup();
        assert_eq!(
            distinct.len(),
            4,
            "the four combinations must name four different profiles, or one of the two axes is \
             being ignored: {all:?}"
        );
    }

    #[test]
    fn a_hunt_across_trunks_that_want_different_media_takes_the_first_and_says_so() {
        // A dial names one profile for the whole hunt — this release sends no per-target profile, which
        // siphon-sip only gained at 1.15.1 — so the only honest options are "the first trunk's" and "refuse the call". Refusing a
        // call because two trunks disagree about SRTP would take outbound calling out over a setting,
        // so it takes the first and the divergence is logged rather than passed over.
        let legs = [
            carrier_leg(trunks::CarrierMedia::Srtp),
            carrier_leg(trunks::CarrierMedia::Plain),
        ];
        assert_eq!(
            outbound_arguments(
                &legs,
                CallerOrigin::Elsewhere,
                false,
                30_000,
                WhenAnswered::ConnectTheWaitingCaller,
            )["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::TRUNK_SRTP_PROFILE),
            "the first trunk in the hunt decides"
        );
        // Reversed, to prove it really is the first and not the strictest or the last.
        let reversed = [
            carrier_leg(trunks::CarrierMedia::Plain),
            carrier_leg(trunks::CarrierMedia::Srtp),
        ];
        assert_eq!(
            outbound_arguments(
                &reversed,
                CallerOrigin::Elsewhere,
                false,
                30_000,
                WhenAnswered::ConnectTheWaitingCaller,
            )["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::TRUNK_PROFILE)
        );
    }

    #[test]
    fn each_branch_of_a_hunt_presents_its_own_carriers_identity() {
        let leg = |host: &str, account: &str| OutboundLeg {
            credentials: None,
            carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
            relay: None,
            uri: format!("sip:+15550100@{host}"),
            next_hop: format!("sip:{host}:5060;transport=udp"),
            from: Some(format!("sip:{account}@{host}")),
            p_asserted_identity: None,
            headers: Vec::new(),
            whatsapp: false,
        };
        let arguments = outbound_arguments(
            &[leg("first.test", "one"), leg("second.test", "two")],
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        assert_eq!(arguments["targets"][0]["from"], "sip:one@first.test");
        assert_eq!(arguments["targets"][1]["from"], "sip:two@second.test");
    }

    #[test]
    fn a_trunk_with_no_account_of_its_own_names_no_identity_at_all() {
        // Authentication by source address: there is no account to present, and naming an empty
        // `from` would be refused as a malformed URI before anything rang.
        let arguments = outbound_arguments(
            &[OutboundLeg {
                credentials: None,
                carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
                relay: None,
                uri: "sip:+15550100@carrier.test".to_owned(),
                next_hop: "sip:carrier.test:5060;transport=udp".to_owned(),
                from: None,
                p_asserted_identity: None,
                headers: Vec::new(),
                whatsapp: false,
            }],
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        let target = &arguments["targets"][0];
        assert!(target.get("from").is_none(), "no from: {target}");
        assert!(target.get("p_asserted_identity").is_none());
    }

    #[test]
    fn a_prompt_leg_for_one_of_our_phones_is_anchored_on_where_its_signalling_came_from() {
        // The silent-mailbox fault: an internal call that nobody answered reached voicemail, the greeting
        // and the beep went to the LAN address the phone signalled, and the stored message held no audio.
        // The same defect as the call out, one leg in instead of two.
        assert_eq!(
            anchor_profile(CallerOrigin::RegisteredPhone),
            PHONE_ANCHOR_PROFILE,
            "a phone of ours sends its media from its NAT's binding, not from the address it signalled"
        );
        // A carrier's call, delivered to an announcement, an IVR menu or a mailbox: its media really
        // leaves the address it signalled, so it keeps the gate that address earns.
        assert_eq!(anchor_profile(CallerOrigin::Elsewhere), ANCHOR_PROFILE);
    }

    /// The hold music asks for the token the engine reads as endless, and asks for it by the name the
    /// contract spells rather than by a string of ours.
    ///
    /// **The token is the whole feature.** `repeat: 2` plays twice; an absent `repeat` plays once and
    /// answers `ok`, which a caller on hold hears as music followed by silence for the rest of their
    /// wait. So this asserts the wire value and not merely that something was named.
    #[test]
    fn hold_music_asks_the_engine_to_play_until_it_is_stopped() {
        assert_eq!(
            looping_play_arguments("/prompts/hold.wav"),
            serde_json::json!({ "file": "/prompts/hold.wav", "repeat": "inf" })
        );
        // And an ordinary prompt does not, or every announcement in every flow would run for ever.
        assert!(
            !serde_json::to_string(&serde_json::json!(PlayRepeat::Times(1)))
                .unwrap_or_default()
                .contains("inf")
        );
    }

    /// The ringback a warm transfer holds a caller with names the tone where a prompt names its file, and
    /// asks for the same endless token: without `repeat` the engine plays one cycle (a second of tone) and
    /// the caller hears silence for the rest of the wait.
    #[test]
    fn the_ringback_tone_asks_the_engine_to_play_until_it_is_stopped() {
        assert_eq!(
            looping_tone_arguments("ringback_eu"),
            serde_json::json!({ "tone": "ringback_eu", "repeat": "inf" })
        );
        assert!(looping_tone_arguments("ringback_na").get("file").is_none());
    }

    fn ims_line(impu: &str) -> RingTarget {
        RingTarget::Ims(ImsLeg {
            uri: impu.to_owned(),
            route: vec!["<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>".to_owned()],
            p_asserted_identity: Some("sip:+15550142@ims.example.test".to_owned()),
            from: Some("sip:+15550142@ims.example.test".to_owned()),
            headers: vec![(
                "P-Charging-Vector".to_owned(),
                "icid-value=abc123".to_owned(),
            )],
        })
    }

    #[test]
    fn an_ims_line_is_rung_through_the_route_it_came_in_with_and_carries_the_asserted_caller() {
        let arguments = ring_arguments(
            &[ims_line("sip:+15550100@ims.example.test")],
            20_000,
            &[],
            // A presented caller at the organisation's SIP domain means nothing inside the IMS, so it is
            // not put on an IMS line's branch.
            Some(&PresentedCaller {
                uri: "sip:+15550142@office.test".to_owned(),
                display: "Test Caller".to_owned(),
            }),
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            arguments["targets"],
            serde_json::json!([{
                "uri": "sip:+15550100@ims.example.test",
                "route": ["<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>"],
                "p_asserted_identity": "sip:+15550142@ims.example.test",
                // The caller's own identity pins the From, never this server's host.
                "from": "sip:+15550142@ims.example.test",
                "headers": {"P-Charging-Vector": "icid-value=abc123"},
            }])
        );
    }

    #[test]
    fn a_ring_of_ims_lines_alone_relays_the_media_until_the_caller_has_been_anchored() {
        let waiting = ring_arguments(
            &[ims_line("sip:+15550100@ims.example.test")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert!(
            waiting.get("profile").is_none(),
            "both parties are IMS endpoints, so nothing is anchored: {waiting}"
        );
        let anchored = ring_arguments(
            &[ims_line("sip:+15550100@ims.example.test")],
            20_000,
            &[],
            None,
            WhenAnswered::BridgeOntoTheCallersAnchor,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            anchored["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::TRUNK_PROFILE)
        );
        // A phone registered here among the targets keeps the anchor a phone needs.
        let mixed = ring_arguments(
            &[
                ims_line("sip:+15550100@ims.example.test"),
                aor("sip:201@office.test"),
            ],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            mixed["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::PHONE_PROFILE)
        );
    }

    #[test]
    fn a_session_handed_back_goes_through_its_route_with_its_identity_and_charging_vector() {
        let RingTarget::Ims(leg) = ims_line("sip:+15550100@ims.example.test;user=phone") else {
            unreachable!("built as an IMS line");
        };
        let arguments = continue_arguments(&leg);
        assert_eq!(
            arguments,
            serde_json::json!({
                "strategy": "sequential",
                "targets": [{
                    "uri": "sip:+15550100@ims.example.test;user=phone",
                    "route": ["<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>"],
                    "headers": {
                        "P-Charging-Vector": "icid-value=abc123",
                        "P-Asserted-Identity": "<sip:+15550142@ims.example.test>",
                    },
                }],
            })
        );
    }

    #[test]
    fn a_ring_is_anchored_at_the_relay() {
        let arguments = ring_arguments(
            &[aor("sip:201@office.test")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            arguments["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::PHONE_PROFILE),
            "a phone answers SRTP from its own LAN, so the relay owns both sides"
        );
        assert_eq!(arguments["strategy"], "parallel");
        assert_eq!(arguments["timeout"], 20);
    }

    #[test]
    fn a_ring_group_is_anchored_too_and_keeps_every_target() {
        // siphon-sip 1.10.0 forks a profiled dial, offering the one anchored body to every branch, so
        // a group no longer has to choose between ringing and being heard.
        let arguments = ring_arguments(
            &[aor("sip:201@office.test"), aor("sip:202@office.test")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            arguments["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::PHONE_PROFILE)
        );
        assert_eq!(
            arguments["targets"],
            serde_json::json!([{ "aor": "sip:201@office.test" }, { "aor": "sip:202@office.test" }])
        );
    }

    #[test]
    fn a_ring_for_a_caller_a_prompt_answered_bridges_it_and_gives_it_a_ringback() {
        let arguments = ring_arguments(
            &[aor("sip:201@office.test")],
            20_000,
            &[],
            None,
            WhenAnswered::BridgeOntoTheCallersAnchor,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            arguments["on_answer"], "bridge",
            "the answer is bridged onto the caller's anchor; connecting is refused on an answered call"
        );
        assert_eq!(
            arguments["ringback"],
            serde_json::json!(true),
            "an answered caller hears nothing at all between the prompt and the pickup otherwise"
        );
        // Everything else about the ring is unchanged: still anchored, still forked to every target.
        assert_eq!(
            arguments["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::PHONE_PROFILE)
        );
        assert_eq!(arguments["strategy"], "parallel");
    }

    /// A queue's offer bridges and asks for **no** ringback, because the caller already has the queue's
    /// hold music on that anchor.
    ///
    /// **`ringback: false` is asserted as present, not merely as not-true.** siphon-sip plays its default
    /// ringback on any bridging dial whose `ringback` is absent (`parse_ringback`, v1.13.0: an absent
    /// value yields `DEFAULT_RINGBACK`), so leaving the argument out is asking for one — and a ringback
    /// started over the hold music supersedes it, so the caller hears a ring cadence for the ring and
    /// nothing at all afterwards. The ordinary bridging ring beside it is the control: that one does want
    /// one, so this is not a test that no dial ever asks for a ringback.
    #[test]
    fn a_queues_offer_bridges_and_asks_for_no_ringback_where_an_ordinary_ring_asks_for_one() {
        let offered = ring_arguments(
            &[aor("sip:202@office.test")],
            20_000,
            &[],
            None,
            WhenAnswered::BridgeWithoutARingback,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(offered["on_answer"], serde_json::json!("bridge"));
        assert_eq!(
            offered["ringback"],
            serde_json::json!(false),
            "a queued caller keeps its hold music: {offered}"
        );

        let rung = ring_arguments(
            &[aor("sip:202@office.test")],
            20_000,
            &[],
            None,
            WhenAnswered::BridgeOntoTheCallersAnchor,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(rung["ringback"], serde_json::json!(true));
    }

    #[test]
    fn a_ring_for_a_caller_still_waiting_names_neither_of_those() {
        // Not merely unnecessary: `ringback` on a connecting dial is refused `bad_request`, because the
        // caller is not answered and what it hears is the callee's own ringback, relayed.
        let arguments = ring_arguments(
            &[aor("sip:201@office.test")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert!(arguments.get("on_answer").is_none(), "{arguments}");
        assert!(arguments.get("ringback").is_none(), "{arguments}");
    }

    #[test]
    fn a_call_out_after_a_prompt_bridges_the_answered_caller_too() {
        // A divert to a number outside, and a call out, reach an answered caller by the same route a ring
        // does: one leg placed, bridged onto the anchor when it answers.
        let legs = [OutboundLeg {
            credentials: None,
            carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
            relay: None,
            uri: "sip:+15550100@carrier.test".to_owned(),
            next_hop: "sip:carrier.test:5060;transport=udp".to_owned(),
            from: Some("sip:account@carrier.test".to_owned()),
            p_asserted_identity: None,
            headers: Vec::new(),
            whatsapp: false,
        }];
        let bridged = outbound_arguments(
            &legs,
            CallerOrigin::Elsewhere,
            false,
            30_000,
            WhenAnswered::BridgeOntoTheCallersAnchor,
        );
        assert_eq!(bridged["on_answer"], "bridge");
        assert_eq!(bridged["ringback"], serde_json::json!(true));
        let connecting = outbound_arguments(
            &legs,
            CallerOrigin::Elsewhere,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        assert!(connecting.get("on_answer").is_none(), "{connecting}");
    }

    #[test]
    fn the_ringback_a_bridging_dial_plays_is_never_read_as_the_flows_own_prompt() {
        // It would otherwise be indistinguishable from a greeting finishing, and the flow would step on
        // to whatever follows while the ring it started is still running.
        assert!(is_the_ringback(&serde_json::json!({
            "source": "tone", "origin": "ringback", "completed": false, "reason": "stopped"
        })));
        // A prompt the flow asked for carries no origin at all, and must still be heard.
        assert!(!is_the_ringback(&serde_json::json!({
            "source": "file", "completed": true, "reason": "completed"
        })));
    }

    #[test]
    fn a_sub_second_ring_is_not_truncated_to_no_ring_at_all() {
        let arguments = ring_arguments(
            &[aor("sip:201@office.test")],
            400,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(arguments["timeout"], 1);
    }

    #[test]
    fn every_rung_phone_is_shown_the_caller_named_on_its_own_branch() {
        let caller = PresentedCaller {
            uri: "sip:+15550142@office.test".to_owned(),
            display: "Test Caller".to_owned(),
        };
        let arguments = ring_arguments(
            &[aor("sip:201@office.test"), aor("sip:202@office.test")],
            20_000,
            &[],
            Some(&caller),
            WhenAnswered::BridgeOntoTheCallersAnchor,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(
            arguments["targets"],
            serde_json::json!([
                {"aor": "sip:201@office.test", "from": "sip:+15550142@office.test", "from_display": "Test Caller", "offer": "early"},
                {"aor": "sip:202@office.test", "from": "sip:+15550142@office.test", "from_display": "Test Caller", "offer": "early"},
            ])
        );
        // Not on the dial: siphon-sip keeps a dial-level `from` on the call for the legs that follow.
        assert!(arguments.get("from").is_none(), "{arguments}");
        assert!(arguments.get("from_display").is_none(), "{arguments}");
    }

    #[test]
    fn a_caller_with_no_display_name_is_presented_with_an_empty_one_rather_than_none_named() {
        // The field is written even when empty: a `from` named without it is a different request.
        let caller = PresentedCaller {
            uri: "sip:+15550142@office.test".to_owned(),
            display: String::new(),
        };
        let arguments = ring_arguments(
            &[aor("sip:201@office.test")],
            20_000,
            &[],
            Some(&caller),
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(arguments["targets"][0]["from_display"], "");
    }

    #[test]
    fn a_call_that_no_longer_exists_is_gone_not_a_failure() {
        for message in ["no such channel", "call is gone", "media session is gone"] {
            assert_eq!(
                verb_error(ControlError::command(
                    ControlErrorCode::NotFound,
                    message.to_owned()
                )),
                VerbError::Gone,
                "{message}"
            );
        }
    }

    #[test]
    fn an_extension_with_no_registered_phone_is_the_target_missing_not_the_call() {
        // siphon-sip 1.10.0's own two wordings for it, verbatim: one target that resolved to nothing,
        // and every target resolving to nothing.
        for message in [
            "no registered contact for sip:203@office.test",
            "no registered contact for any target",
        ] {
            assert_eq!(
                verb_error(ControlError::command(
                    ControlErrorCode::NotFound,
                    message.to_owned()
                )),
                VerbError::TargetNotFound(message.to_owned()),
                "{message}"
            );
        }
    }

    #[test]
    fn a_missing_target_says_the_target_is_missing_and_never_that_the_call_is_gone() {
        // The whole point of the variant: this string ends up in a log line an operator reads while
        // the call it is about is still up, and it used to claim the caller had hung up.
        let error = verb_error(ControlError::command(
            ControlErrorCode::NotFound,
            "no registered contact for sip:203@office.test".to_owned(),
        ));
        let said = error.to_string();
        assert!(said.contains("target is not there"), "{said}");
        assert!(!said.contains("call is already gone"), "{said}");
    }

    #[test]
    fn a_refusal_keeps_its_code_and_message() {
        assert_eq!(
            verb_error(ControlError::command(
                ControlErrorCode::InvalidState,
                "already answered".to_owned()
            )),
            VerbError::Refused {
                code: "InvalidState".to_owned(),
                message: "already answered".to_owned(),
            }
        );
    }

    /// A bridge the media engine would not join (siphon-sip 1.32.0) names its reason and the engine's own token in the
    /// message, so the error the call logs says which refusal it was; a refusal with no details is unchanged.
    #[test]
    fn a_refused_join_names_its_reason_and_the_engines_token() {
        let refused = verb_error(ControlError::command_with_details(
            ControlErrorCode::InvalidState,
            "the media engine refused to join the leg".to_owned(),
            serde_json::json!({
                "reason": "join_leg_refused",
                "token": "join-leg-codec-mismatch",
                "channel": "ch-1",
                "sip_call_id": "abc",
            }),
        ));
        let VerbError::Refused { code, message } = refused else {
            panic!("expected a refusal");
        };
        assert_eq!(code, "InvalidState");
        assert!(message.contains("join_leg_refused"), "{message}");
        assert!(message.contains("join-leg-codec-mismatch"), "{message}");
    }

    /// **The refusal a retry could get past is the one the client really sends.**
    ///
    /// `VerbError::is_a_state_a_retry_could_get_past` carries one spelling of a value this crate does not
    /// own: `verb_error` above fills `code` with the *Debug* form of the client's enum, which writes it
    /// `InvalidState`, while the wire and siphon-sip's own documentation say `invalid_state`. Both read
    /// perfectly and only one matches. So the predicate is driven here through the real mapping from the
    /// client's own variant, rather than compared against a literal: this is the only place in the crate
    /// that may name `ControlErrorCode`, and therefore the only place that can hold the two together.
    ///
    /// Written after the pickup's bridge retry was built against the other spelling. Its unit tests
    /// passed — the fake had been written to agree with the mistake — and on a real stack the retry never
    /// fired once, so every pickup of a caller that was still waiting failed on the first collision.
    #[test]
    fn the_state_a_retry_could_get_past_is_the_one_the_client_really_sends() {
        let refused = verb_error(ControlError::command(
            ControlErrorCode::InvalidState,
            "leg already has a re-INVITE outstanding (RFC 3261 §14.1)".to_owned(),
        ));
        assert!(
            refused.is_a_state_a_retry_could_get_past(),
            "the retry will never fire: {refused:?}"
        );
        // And the controls, so this is about that one code rather than a predicate that says yes to
        // everything. `NotFound` is excluded here because `verb_error` maps it to `Gone` rather than to a
        // refusal at all.
        for other in [
            ControlErrorCode::BadRequest,
            ControlErrorCode::Forbidden,
            ControlErrorCode::Unavailable,
            ControlErrorCode::UnsupportedVerb,
        ] {
            let refused = verb_error(ControlError::command(other, "no".to_owned()));
            assert!(
                !refused.is_a_state_a_retry_could_get_past(),
                "{other:?} is not a state that settles: {refused:?}"
            );
        }
    }

    fn leg(audio: siphon_pbx_core::voice_bot_audio::AudioSettings) -> BotLeg {
        BotLeg {
            bot: "bot-under-test".to_owned(),
            media: BotMedia::BotTurns,
            audio,
            resumed: None,
            joined: None,
        }
    }

    fn echo_off() -> siphon_pbx_core::voice_bot_audio::AudioSettings {
        siphon_pbx_core::voice_bot_audio::AudioSettings {
            echo_cancellation: Some(false),
            ..Default::default()
        }
    }

    #[test]
    fn a_ring_is_a_bare_180_that_names_the_contact_host_only_where_the_answer_does() {
        // Compared as text against literals: no body, no content type and no media, since siphon-sip's
        // `ring` refuses all three and a 180 that carried SDP would be early media.
        assert_eq!(
            serde_json::to_string(&ring_verb_arguments(None)).expect("json"),
            "{}"
        );
        assert_eq!(
            serde_json::to_string(&ring_verb_arguments(Some("sbc.example.com"))).expect("json"),
            r#"{"contact_host":"sbc.example.com"}"#
        );
        // The control: the answer that follows names the same host the same way.
        assert_eq!(
            answer_arguments("anchor", None, Some("sbc.example.com"))["contact_host"],
            ring_verb_arguments(Some("sbc.example.com"))["contact_host"]
        );
    }

    #[test]
    fn a_forwarding_notice_is_a_bodyless_headerless_181_so_it_cannot_name_anyone() {
        // Compared as text against literals: siphon-sip's `progress` takes `headers`, `body` and `anchor`,
        // and none of them is sent. A 181 with a History-Info or Diversion header would tell the caller
        // who the call went to, which a served user who withholds their identity must not do.
        assert_eq!(
            serde_json::to_string(&forwarding_notice_arguments(None)).expect("json"),
            r#"{"code":181,"reason":"Call Is Being Forwarded"}"#
        );
        assert_eq!(
            serde_json::to_string(&forwarding_notice_arguments(Some("sbc.example.com")))
                .expect("json"),
            r#"{"code":181,"contact_host":"sbc.example.com","reason":"Call Is Being Forwarded"}"#
        );
    }

    #[test]
    fn a_breakout_hand_back_names_why_in_the_metadata_and_every_other_attach_sends_none() {
        use siphon_pbx_flow::executor::Resumed;
        let arguments = || {
            bot_bridge_arguments(
                CallerOrigin::Elsewhere,
                BotMedia::BotTurns,
                "wss://bot.test/c",
            )
        };
        // Compared as text against a literal, not against the builder's own output.
        let resumed = with_resumed(arguments(), Some(Resumed::Breakout));
        assert_eq!(
            resumed["metadata"],
            serde_json::json!({"resumed": "breakout"})
        );
        assert_eq!(resumed["mode"], "bridge", "the bridge is still a bridge");
        // The control: no reason means no `metadata` key at all, byte for byte the arguments it had.
        let plain = with_resumed(arguments(), None);
        assert_eq!(plain, arguments());
        assert!(plain.get("metadata").is_none(), "{plain}");
    }

    /// What a bot a listener brought in is told, with the reason, for the arguments below.
    fn joined_as(
        mode: siphon_pbx_core::call_join::JoinMode,
        party: Option<JoinParty>,
    ) -> crate::control::JoinedAs {
        crate::control::JoinedAs {
            mode,
            party,
            reason: "keyword heard".to_owned(),
        }
    }

    fn joining_leg(joined: Option<crate::control::JoinedAs>) -> BotLeg {
        BotLeg {
            joined,
            ..leg(siphon_pbx_core::voice_bot_audio::AudioSettings::default())
        }
    }

    /// **The exact JSON siphon-sip 1.31.0 is sent**, as text against literals: the names are the agreed ones
    /// (`party` on the bridge, `offerer` or `answerer`) and a field that is not in the contract is a field the
    /// engine refuses. The bot's own metadata keeps the PBX's words.
    #[test]
    fn a_take_over_sends_the_bridge_with_the_party_it_replaces_and_why_in_the_metadata() {
        use siphon_pbx_core::call_join::JoinMode;
        for (party, wire, ours) in [
            (JoinParty::Caller, "offerer", "caller"),
            (JoinParty::Callee, "answerer", "callee"),
        ] {
            let sent = take_over_arguments(
                party,
                CallerOrigin::RegisteredPhone,
                &joining_leg(Some(joined_as(JoinMode::TakeOver, Some(party)))),
                "wss://bot.test/c",
            );
            // The profile's own name is the media rule's, so it is read from the one function that makes it.
            let profile = bot_profile(CallerOrigin::RegisteredPhone, BotMedia::BotTurns);
            assert_eq!(
                sent,
                serde_json::json!({
                    "ws_uri": "wss://bot.test/c",
                    "mode": "bridge",
                    "profile": profile,
                    "party": wire,
                    "metadata": {"joined": {
                        "mode": "take_over",
                        "party": ours,
                        "reason": "keyword heard"
                    }}
                })
            );
        }
    }

    #[test]
    fn a_join_sends_mode_join_with_no_whisper_to_and_a_whisper_names_who_hears_it() {
        use siphon_pbx_core::call_join::JoinMode;
        let origin = CallerOrigin::Elsewhere;
        // The raw profile whatever the bot's own setting (the leg is `bot_turns`): a join runs no processing.
        let profile = "voice_bot_raw";
        // The three-way join: no `whisper_to` key at all, never `null`.
        let three_way = join_arguments(
            None,
            origin,
            &joining_leg(Some(joined_as(JoinMode::Join, None))),
            "wss://bot.test/c",
        );
        assert_eq!(
            three_way,
            serde_json::json!({
                "ws_uri": "wss://bot.test/c",
                "mode": "join",
                "profile": profile,
                "metadata": {"joined": {"mode": "join", "reason": "keyword heard"}}
            })
        );
        assert!(three_way.get("whisper_to").is_none(), "{three_way}");
        // The whisper, to each party.
        for (party, wire, ours) in [
            (JoinParty::Caller, "offerer", "caller"),
            (JoinParty::Callee, "answerer", "callee"),
        ] {
            let whisper = join_arguments(
                Some(party),
                origin,
                &joining_leg(Some(joined_as(JoinMode::Whisper, Some(party)))),
                "wss://bot.test/c",
            );
            assert_eq!(
                whisper,
                serde_json::json!({
                    "ws_uri": "wss://bot.test/c",
                    "mode": "join",
                    "profile": profile,
                    "whisper_to": wire,
                    "metadata": {"joined": {
                        "mode": "whisper",
                        "party": ours,
                        "reason": "keyword heard"
                    }}
                })
            );
        }
    }

    #[test]
    fn a_take_over_carries_the_bots_own_audio_settings_and_a_join_only_its_wire_rate() {
        use siphon_pbx_core::call_join::JoinMode;
        let tuned = siphon_pbx_core::voice_bot_audio::AudioSettings {
            echo_cancellation: Some(true),
            ws_vad: Some(true),
            ws_sample_rate: Some(24000),
            ..Default::default()
        };
        let tuned_leg = BotLeg {
            joined: Some(joined_as(JoinMode::Join, None)),
            ..leg(tuned)
        };
        // A take-over is the bot's far side, so every setting goes.
        assert_eq!(
            take_over_arguments(
                JoinParty::Caller,
                CallerOrigin::Elsewhere,
                &tuned_leg,
                "wss://x"
            )["media_flags"],
            serde_json::json!({"echo_cancellation": true, "ws_vad": true, "ws_sample_rate": 24000})
        );
        // A join takes the wire rate alone: the engine refuses the canceller and the detector on one.
        let joined = join_arguments(None, CallerOrigin::Elsewhere, &tuned_leg, "wss://x");
        assert_eq!(
            joined["media_flags"],
            serde_json::json!({"ws_sample_rate": 24000})
        );
        assert_eq!(joined["profile"], "voice_bot_raw");
        // A bot tuned only in what a join drops sends no `media_flags` key on a join at all.
        let echo_only = BotLeg {
            joined: Some(joined_as(JoinMode::Join, None)),
            ..leg(echo_off())
        };
        let joined = join_arguments(None, CallerOrigin::RegisteredPhone, &echo_only, "wss://x");
        assert!(joined.get("media_flags").is_none(), "{joined}");
        assert_eq!(joined["profile"], "phone_voice_bot_raw");
    }

    #[test]
    fn a_hand_over_that_joined_nothing_sends_no_joined_metadata() {
        // The control for the above: the voice block's own attach has no `joined`, nor a `party`.
        let plain = with_joined(
            bot_bridge_arguments(CallerOrigin::Elsewhere, BotMedia::BotTurns, "wss://x"),
            None,
        );
        assert!(plain.get("metadata").is_none(), "{plain}");
        assert!(plain.get("party").is_none(), "{plain}");
    }

    #[test]
    fn a_joined_reason_is_merged_into_the_metadata_a_breakout_made_and_never_replaces_it() {
        use siphon_pbx_core::call_join::JoinMode;
        let merged = with_joined(
            with_resumed(
                bot_bridge_arguments(CallerOrigin::Elsewhere, BotMedia::BotTurns, "wss://x"),
                Some(siphon_pbx_flow::executor::Resumed::Breakout),
            ),
            Some(&joined_as(JoinMode::Join, None)),
        );
        assert_eq!(merged["metadata"]["resumed"], "breakout");
        assert_eq!(merged["metadata"]["joined"]["mode"], "join");
    }

    #[test]
    fn a_take_over_is_done_only_when_the_engine_names_the_party_it_was_asked_for() {
        use serde_json::json;
        let bridged = |party: &str| json!({"channel": "c1", "state": "bridged", "party": party});
        // The positive controls: each party, named back as asked.
        assert_eq!(
            took_another_party(&bridged("offerer"), JoinParty::Caller),
            None
        );
        assert_eq!(
            took_another_party(&bridged("answerer"), JoinParty::Callee),
            None
        );
        // The other party, and a reply that names none (an engine that ignored `party`), are not done.
        assert_eq!(
            took_another_party(&bridged("offerer"), JoinParty::Callee).as_deref(),
            Some("the offerer")
        );
        assert_eq!(
            took_another_party(
                &json!({"channel": "c1", "state": "bridged"}),
                JoinParty::Caller
            )
            .as_deref(),
            Some("a party it did not name")
        );
    }

    #[test]
    fn hold_music_to_one_party_is_the_endless_play_with_the_party_named() {
        assert_eq!(
            hold_party_arguments(
                JoinParty::Callee,
                &HoldSource::File("/prompts/hold.wav".into())
            ),
            serde_json::json!({"file": "/prompts/hold.wav", "repeat": "inf", "party": "answerer"})
        );
        assert_eq!(
            hold_party_arguments(JoinParty::Caller, &HoldSource::Tone("ringback_eu".into())),
            serde_json::json!({"tone": "ringback_eu", "repeat": "inf", "party": "offerer"})
        );
        assert_eq!(
            release_party_arguments(JoinParty::Callee),
            serde_json::json!({"party": "answerer"})
        );
    }

    #[test]
    fn ending_a_join_stops_the_join_and_names_no_other_mode() {
        // `mode: join`, so a call that also has a bridge and tees loses neither.
        assert_eq!(end_join_arguments(), serde_json::json!({"mode": "join"}));
    }

    #[test]
    fn a_bot_that_changes_no_audio_setting_hands_over_with_the_verbs_it_always_had() {
        // Compared as text against literals, not against the builders' own output: the promise is that a bot
        // with an empty `audio` sends what every bot sent before the setting existed, byte for byte, and a
        // comparison of the builder with itself would pass whatever it emitted.
        let empty = siphon_pbx_core::voice_bot_audio::AudioSettings::default();
        let answered = with_media_flags(
            answer_arguments(
                bot_profile(CallerOrigin::Elsewhere, BotMedia::BotTurns),
                Some("wss://bot.test/call?call={call_id}&session=t"),
                None,
            ),
            "answer",
            &leg(empty),
        );
        assert_eq!(
            serde_json::to_string(&answered).expect("json"),
            r#"{"anchor":true,"profile":"voice_bot_bot_turns","ws_uri":"wss://bot.test/call?call={call_id}&session=t"}"#
        );
        let attached = with_media_flags(
            bot_bridge_arguments(CallerOrigin::RegisteredPhone, BotMedia::BotTurns, "wss://x"),
            "stream_start",
            &leg(empty),
        );
        assert_eq!(
            serde_json::to_string(&attached).expect("json"),
            r#"{"mode":"bridge","profile":"phone_voice_bot_bot_turns","ws_uri":"wss://x"}"#
        );
    }

    #[test]
    fn a_bot_that_changes_a_setting_sends_only_that_setting_beside_its_presets_profile() {
        for (verb, arguments) in [
            (
                "answer",
                answer_arguments(
                    bot_profile(CallerOrigin::Elsewhere, BotMedia::BotTurns),
                    Some("wss://x"),
                    None,
                ),
            ),
            (
                "stream_start",
                bot_bridge_arguments(CallerOrigin::Elsewhere, BotMedia::BotTurns, "wss://x"),
            ),
        ] {
            let sent = with_media_flags(arguments.clone(), verb, &leg(echo_off()));
            // The preset still names the profile, and nothing else of the arguments moved.
            assert_eq!(sent["profile"], "voice_bot_bot_turns", "{verb}");
            assert_eq!(
                sent["media_flags"],
                serde_json::json!({"echo_cancellation": false}),
                "{verb}: only what the bot changes"
            );
            let mut without = sent.clone();
            without
                .as_object_mut()
                .expect("an object")
                .remove("media_flags");
            assert_eq!(without, arguments, "{verb}");
        }
    }

    #[test]
    fn an_early_offer_or_a_bridge_naming_no_profile_keeps_the_bots_settings_off_the_verb() {
        // siphon-sip refuses `media_flags` on both shapes, so sending them would fail the hand-over; they are
        // left off and the call runs the preset.
        let early = serde_json::json!({"anchor": true, "profile": "voice_bot", "offer": "early"});
        assert_eq!(
            with_media_flags(early.clone(), "answer", &leg(echo_off())),
            early
        );
        let profileless = serde_json::json!({"ws_uri": "wss://x", "mode": "bridge"});
        assert_eq!(
            with_media_flags(profileless.clone(), "stream_start", &leg(echo_off())),
            profileless
        );
        let null_profile =
            serde_json::json!({"ws_uri": "wss://x", "mode": "bridge", "profile": null});
        assert_eq!(
            with_media_flags(null_profile.clone(), "stream_start", &leg(echo_off())),
            null_profile
        );
        // The control: the same settings on a bridge that names a profile are carried.
        let named =
            serde_json::json!({"ws_uri": "wss://x", "mode": "bridge", "profile": "voice_bot"});
        assert!(
            with_media_flags(named, "stream_start", &leg(echo_off()))
                .get("media_flags")
                .is_some()
        );
    }

    #[test]
    fn a_bot_leg_is_answered_with_the_profile_that_matches_who_is_calling_and_who_runs_the_turns() {
        // The same split an anchored prompt leg makes, and it has to be made here too: one of our own
        // phones signals a LAN address in `c=` and needs the source hint, while a carrier signals an
        // address its media really leaves, so hinting that one would be a guess rather than a fix.
        // Hardcoding the hinted profile would have silently mis-aimed every inbound carrier call. And the
        // bot's own media setting picks between the three treatments, so every combination is its own name.
        use CallerOrigin::{Elsewhere, RegisteredPhone};
        for (caller, media, expected) in [
            (
                RegisteredPhone,
                BotMedia::EngineTurns,
                PHONE_VOICE_BOT_PROFILE,
            ),
            (Elsewhere, BotMedia::EngineTurns, VOICE_BOT_PROFILE),
            (
                RegisteredPhone,
                BotMedia::BotTurns,
                PHONE_VOICE_BOT_BOT_TURNS_PROFILE,
            ),
            (Elsewhere, BotMedia::BotTurns, VOICE_BOT_BOT_TURNS_PROFILE),
            (RegisteredPhone, BotMedia::Raw, PHONE_VOICE_BOT_RAW_PROFILE),
            (Elsewhere, BotMedia::Raw, VOICE_BOT_RAW_PROFILE),
        ] {
            assert_eq!(bot_profile(caller, media), expected, "{caller:?} {media:?}");
        }
        // And a bot leg is never answered with a prompt anchor: those set none of the WebSocket or DSP
        // knobs, so the bot would get a leg with no detector, no canceller and the codec's own rate.
        for media in BotMedia::ALL {
            for caller in [RegisteredPhone, Elsewhere] {
                assert_ne!(bot_profile(caller, media), ANCHOR_PROFILE);
                assert_ne!(bot_profile(caller, media), PHONE_ANCHOR_PROFILE);
            }
        }
    }

    #[test]
    fn the_bridge_events_the_engine_sends_are_the_sdks_typed_ones_and_not_opaque_names() {
        // The regression test for a bug a live call had to find. `pump_events` matched
        // `SipEvent::Other("WsBridgeStarted")` because that is how `DialFailed` arrives, it compiled, and
        // it matched nothing: the events reached the adapter and were logged as needing no action, so a
        // bot that never opened its socket and one that opened it looked identical from the call log.
        //
        // Asserting the mapping rather than the handler, because it is the mapping that was wrong. A name
        // that gains a typed variant in a later SDK silently stops matching an `Other` arm, and a name
        // that loses one silently stops matching a typed arm, so this pins both directions.
        for (name, expected) in [
            ("WsBridgeStarted", SipEvent::WsBridgeStarted),
            ("WsBridgeEnded", SipEvent::WsBridgeEnded),
        ] {
            let kind = SipEvent::from(name);
            assert_eq!(kind, expected, "{name} is a typed event");
            assert!(
                !matches!(kind, SipEvent::Other(_)),
                "{name} must not be reached for as an opaque name"
            );
        }
        // The control: a name the SDK has no variant for really is opaque, which is what made the wrong
        // arm look reasonable. It was `DialFailed` until siphon-control-client 0.7.0 gave that one a
        // variant too — and this line is what said so, by failing. `RecordingFinished` is the control now
        // because `pump_events` still reaches for it as an opaque name, so pinning it is load-bearing
        // rather than decorative: the day it gains a variant, this fails instead of the recording
        // silently never being imported.
        assert!(matches!(
            SipEvent::from("RecordingFinished"),
            SipEvent::Other(_)
        ));
    }

    #[test]
    fn the_dial_events_are_the_sdks_typed_ones_and_not_opaque_names() {
        // The same trap as the bridge events above, pointing the other way, and it bit on the
        // siphon-control-client 0.5.0 -> 0.7.0 bump: all four dial events gained a typed variant, so the
        // `SipEvent::Other(name) if name == DIAL_*` arms `pump_events` used stopped matching. It compiles
        // either way and no `FakeControl` test can see it, because those script `CallInput`s directly and
        // never go through `pump_events`. What it costs on a live call: `DialAnswered` lost means a ring
        // that never reports answered, and `DialFailed` lost means a dial whose failure reaches no port —
        // a call left with nothing driving it, which this project calls a bug outright.
        for (name, expected) in [
            (DIAL_BRANCH, SipEvent::DialBranch),
            (DIAL_ANSWERED, SipEvent::DialAnswered),
            (DIAL_BRANCH_FAILED, SipEvent::DialBranchFailed),
            ("DialFailed", SipEvent::DialFailed),
        ] {
            let kind = SipEvent::from(name);
            assert_eq!(kind, expected, "{name} is a typed event");
            assert!(
                !matches!(kind, SipEvent::Other(_)),
                "{name} must not be reached for as an opaque name"
            );
            // And the wire name round-trips, because that is what `branch` dispatches on now that the
            // kind is matched as a variant: a variant whose `as_str` drifted would route a branch event
            // to the wrong arm of `branch` while still matching here.
            assert_eq!(kind.as_str(), name);
        }
    }

    /// A bridge forming on the anchor's own channel becomes the input that re-attaches everything
    /// riding the call's audio — and the peer's copy of the same event becomes nothing.
    ///
    /// **Driven through `input_for`, deliberately.** An actor-level test scripts a `CallInput` straight
    /// into the mailbox and so passes with this arm deleted; the mapping is the part that has twice been
    /// silently wrong across an SDK bump. `ChannelBridged` is a typed variant at both 0.5.0 and 0.7.0, so
    /// an `Other` arm here would compile and match nothing.
    #[test]
    fn a_bridge_on_the_anchors_channel_is_what_asks_for_the_attachments_again() {
        let kind = SipEvent::from("ChannelBridged");
        assert_eq!(kind, SipEvent::ChannelBridged, "it is a typed variant");
        assert!(!matches!(kind, SipEvent::Other(_)));

        let anchor = event(
            "ChannelBridged",
            serde_json::json!({
                "peer_call_id": "peer-1",
                "peer_sip_call_id": "sip-peer-1",
                "role": "anchor",
                "anchored": true,
            }),
        );
        assert_eq!(
            input_for(&anchor, "channel-1"),
            Some(CallInput::MediaSessionReplaced { anchored: true })
        );

        // The same event on the peer's channel describes a leg this call holds nothing against. Acting
        // on it would aim an attachment at the wrong party, so it maps to nothing at all.
        let peer = event(
            "ChannelBridged",
            serde_json::json!({
                "peer_call_id": "anchor-1",
                "peer_sip_call_id": "sip-anchor-1",
                "role": "peer",
                "anchored": true,
            }),
        );
        assert_eq!(input_for(&peer, "channel-1"), None);

        // And `anchored` is carried through rather than assumed: it is false for a pair that was already
        // relaying, which is the shape whose attachment a bridge does NOT take down.
        let relaying = event(
            "ChannelBridged",
            serde_json::json!({
                "peer_call_id": "peer-1",
                "peer_sip_call_id": "sip-peer-1",
                "role": "anchor",
                "anchored": false,
            }),
        );
        assert_eq!(
            input_for(&relaying, "channel-1"),
            Some(CallInput::MediaSessionReplaced { anchored: false })
        );
    }

    /// A refused bridge reaches the call's own path with the stage and status siphon-sip named. Driven
    /// through `input_for`, with the payload shape the SDK's own tests use for it.
    #[test]
    fn a_refused_bridge_reaches_the_call_with_the_stage_and_status() {
        let kind = SipEvent::from("BridgeFailed");
        assert_eq!(kind, SipEvent::BridgeFailed, "it is a typed variant");
        let failed = event(
            "BridgeFailed",
            serde_json::json!({
                "stage": "offering_anchor",
                "code": 401,
                "peer_sip_call_id": "peer@example.invalid",
            }),
        );
        assert_eq!(
            input_for(&failed, "channel-1"),
            Some(CallInput::BridgeFailed {
                stage: "offering_anchor".to_owned(),
                code: Some(401),
                reason: None,
            })
        );
        // A bridging dial the media engine would not join says so, and it is carried as said.
        let refused = event(
            "BridgeFailed",
            serde_json::json!({
                "stage": "setup",
                "reason": "join_leg_refused: join-leg-codec-mismatch",
                "peer_sip_call_id": "peer@example.invalid",
            }),
        );
        assert_eq!(
            input_for(&refused, "channel-1"),
            Some(CallInput::BridgeFailed {
                stage: "setup".to_owned(),
                code: None,
                reason: Some("join_leg_refused: join-leg-codec-mismatch".to_owned()),
            })
        );
        // A status the leg did not give is carried as none, not invented.
        let silent = event(
            "BridgeFailed",
            serde_json::json!({ "stage": "offering_peer" }),
        );
        assert_eq!(
            input_for(&silent, "channel-1"),
            Some(CallInput::BridgeFailed {
                stage: "offering_peer".to_owned(),
                code: None,
                reason: None,
            })
        );
    }

    /// A joined pair the engine parted (siphon-sip 1.32.0) reaches the call, which has to end it; a bridge parted for
    /// any other reason (nothing in this PBX asks for one) does not, so this is the join's refusal and not every
    /// unbridge.
    #[test]
    fn a_joined_pair_the_engine_parted_reaches_the_call_and_another_unbridge_does_not() {
        let kind = SipEvent::from("ChannelUnbridged");
        assert_eq!(kind, SipEvent::ChannelUnbridged, "it is a typed variant");
        for reason in ["join_error", "join_ended"] {
            let parted = event(
                "ChannelUnbridged",
                serde_json::json!({
                    "peer_call_id": "internal-2",
                    "peer_sip_call_id": "peer@example.invalid",
                    "reason": reason,
                }),
            );
            assert_eq!(
                input_for(&parted, "channel-1"),
                Some(CallInput::BridgeParted {
                    reason: reason.to_owned(),
                    peer_sip_call_id: "peer@example.invalid".to_owned(),
                })
            );
        }
        let asked_for = event(
            "ChannelUnbridged",
            serde_json::json!({
                "peer_call_id": "internal-2",
                "peer_sip_call_id": "peer@example.invalid",
                "reason": "unbridged",
            }),
        );
        assert_eq!(input_for(&asked_for, "channel-1"), None);
    }

    /// One event of a handed-over call, as it arrives off the rail.
    #[test]
    fn a_recording_sessions_end_and_its_channels_end_reach_its_actor_and_nothing_else_does() {
        // Untyped in SDK 0.11.0, so it arrives as `Other`; if a later SDK types it, this fails rather than
        // the session silently never being kept.
        assert!(matches!(
            SipEvent::from("RecordingSessionEnded"),
            SipEvent::Other(_)
        ));
        let payload = serde_json::json!({"session_id": "s", "recordings": [], "metadata": {}});
        assert_eq!(
            siprec_input_for(&event("RecordingSessionEnded", payload.clone())),
            Some(crate::siprec::SessionInput::SessionEnded(payload))
        );
        assert_eq!(
            siprec_input_for(&event("StasisEnd", serde_json::json!({"reason": "bye"}))),
            Some(crate::siprec::SessionInput::Ended {
                reason: "bye".to_owned()
            })
        );
        for ignored in [
            "RecordingFinished",
            "RecordingMetadataUpdated",
            "MediaStarted",
        ] {
            assert_eq!(
                siprec_input_for(&event(ignored, serde_json::json!({}))),
                None,
                "{ignored}"
            );
        }
    }

    fn event(name: &str, payload: serde_json::Value) -> CallEvent {
        let frame = siphon_control_client::proto::EventFrame::new(
            name,
            "channel-1",
            "pbx",
            "call-1",
            "sip-call-1",
            payload,
        );
        CallEvent {
            kind: frame.sip_kind(),
            payload: frame.payload.clone(),
            frame,
        }
    }

    #[test]
    fn a_dial_that_answers_reaches_the_flow_through_the_mapping_the_rail_really_uses() {
        // The positive control for the test below, and the one that would have caught the 0.7.0 bump on
        // its own: this drives `input_for` with a frame carrying the wire name, so it exercises the
        // name -> variant -> arm path end to end rather than the name parse alone. With the old
        // `SipEvent::Other(name)` arms this returns `None` and the ring never reports answered.
        // The field names are upstream's own `DialAnsweredPayload`, not ours: `leg_sip_call_id` rather
        // than `sip_call_id`, which is what this fixture got wrong first and what the parser was right
        // about.
        let answered = event(
            DIAL_ANSWERED,
            serde_json::json!({
                "leg_id": "leg-1",
                "leg_sip_call_id": "b-leg@siphon",
                "target": "sip:201@pbx.example.com",
                "aor": "sip:201@pbx.example.com",
                "code": 200,
            }),
        );
        let Some(CallInput::Branch(branch)) = input_for(&answered, "channel-1") else {
            panic!("a DialAnswered must reach the flow as the branch that took the answer");
        };
        assert_eq!(branch.leg_id, "leg-1");
        assert_eq!(
            branch.ended.expect("an answer is an outcome").outcome,
            LegOutcome::Answered
        );

        // And a dial that nobody answered reaches the ring's own port rather than nothing.
        let failed = event(
            "DialFailed",
            serde_json::json!({"code": 480, "reason": "Temporarily Unavailable", "timed_out": false}),
        );
        assert_eq!(
            input_for(&failed, "channel-1"),
            Some(CallInput::RingUnavailable { code: Some(480) }),
            "a DialFailed must reach the flow, or the call is left with nothing driving it"
        );
    }

    /// Every event the flow acts on, driven by its wire name through `input_for`, reaches an arm that
    /// produces an input rather than the catch-all.
    ///
    /// The sweep a control-SDK bump is checked against. The per-event tests above pin the shapes that
    /// already bit; this one holds the rest, so a wire name that gains, loses or renames a typed variant in
    /// a later SDK falls to `other => None` and fails here by name, instead of a keypress, a prompt's end,
    /// a bot's socket or a recording silently never reaching the flow. A `FakeControl` test cannot see
    /// that, because it scripts `CallInput`s past this layer.
    #[test]
    fn every_event_the_flow_acts_on_reaches_its_arm_by_its_wire_name() {
        type Expected = fn(&CallInput) -> bool;
        let cases: [(&str, serde_json::Value, Expected); 13] = [
            (
                "ChannelDtmfReceived",
                serde_json::json!({"digit": "5", "duration_ms": 100}),
                |input| matches!(input, CallInput::Digit { key: '5' }),
            ),
            (
                "PlayFinished",
                serde_json::json!({"play_id": 1, "reason": "completed", "completed": true}),
                |input| matches!(input, CallInput::PlaybackFinished),
            ),
            (
                "PlayFinished",
                serde_json::json!({"play_id": 1, "reason": "error", "completed": false}),
                |input| matches!(input, CallInput::PlaybackFailed { .. }),
            ),
            (
                DIAL_BRANCH,
                serde_json::json!({"leg_id": "leg-1", "leg_sip_call_id": "b@siphon"}),
                |input| matches!(input, CallInput::Branch(branch) if branch.ended.is_none()),
            ),
            (
                DIAL_ANSWERED,
                serde_json::json!({"leg_id": "leg-1", "leg_sip_call_id": "b@siphon", "code": 200}),
                |input| matches!(input, CallInput::Branch(branch) if branch.ended.is_some()),
            ),
            (
                DIAL_BRANCH_FAILED,
                serde_json::json!({"leg_id": "leg-1", "leg_sip_call_id": "b@siphon", "code": 486, "cause": "busy"}),
                |input| matches!(input, CallInput::Branch(branch) if branch.ended.is_some()),
            ),
            (
                "DialFailed",
                serde_json::json!({"code": 486, "timed_out": false}),
                |input| matches!(input, CallInput::RingBusy),
            ),
            (
                "WsBridgeStarted",
                serde_json::json!({"stream_id": "s-1", "sample_rate": 16000}),
                |input| {
                    matches!(
                        input,
                        CallInput::VoiceBotAttached {
                            sample_rate: 16000,
                            ..
                        }
                    )
                },
            ),
            (
                "WsBridgeEnded",
                serde_json::json!({"stream_id": "s-1", "reason": "server_closed", "unexpected": true}),
                |input| matches!(input, CallInput::VoiceBotGone { .. }),
            ),
            (
                "WsTeeStarted",
                serde_json::json!({"stream_id": "t-1", "direction": "both", "channels": 2, "sample_rate": 8000}),
                |input| matches!(input, CallInput::TeeAttached { channels: 2, .. }),
            ),
            (
                "WsTeeEnded",
                serde_json::json!({"stream_id": "t-1", "reason": "call_ended", "frames_sent": 10}),
                |input| {
                    matches!(
                        input,
                        CallInput::TeeEnded {
                            frames_sent: 10,
                            ..
                        }
                    )
                },
            ),
            (
                "RecordingFinished",
                serde_json::json!({"recording_id": "r-1", "reason": "completed", "duration_ms": 900}),
                |input| {
                    matches!(
                        input,
                        CallInput::RecordingFinished {
                            engine_duration_ms: 900,
                            ..
                        }
                    )
                },
            ),
            (
                "ChannelStateChange",
                serde_json::json!({"state": "answered"}),
                |input| matches!(input, CallInput::RingAnswered),
            ),
        ];
        for (name, payload, expected) in cases {
            let arrived = event(name, payload.clone());
            match input_for(&arrived, "channel-1") {
                Some(input) => assert!(
                    expected(&input),
                    "{name} {payload} reached the wrong input: {input:?}"
                ),
                None => panic!("{name} {payload} fell to the catch-all and never reaches the flow"),
            }
        }
        // The control: an event the flow does not act on really does reach the catch-all, so the sweep
        // above is telling arms apart rather than passing on anything that parses.
        assert_eq!(
            input_for(
                &event(
                    "ChannelStateChange",
                    serde_json::json!({"state": "ringing"})
                ),
                "channel-1"
            ),
            None
        );
    }

    /// siphon-sip 1.24.0's `RecordingSourceRemoved` is a typed event with a payload this crate reads, in each
    /// of the three reasons it names and for a source it names no channel for.
    #[test]
    fn a_source_coming_off_a_recording_reaches_the_actor_with_its_reason() {
        assert!(
            !matches!(SipEvent::from("RecordingSourceRemoved"), SipEvent::Other(_)),
            "it is a typed variant, so an `Other` arm would match nothing"
        );
        for reason in ["requested", "source_ended", "source_released"] {
            let arrived = event(
                "RecordingSourceRemoved",
                serde_json::json!({
                    "recording_id": "rec-1", "source_channel": "consult-1", "reason": reason
                }),
            );
            assert_eq!(
                input_for(&arrived, "channel-1"),
                Some(CallInput::RecordingSourceRemoved {
                    recording_id: "rec-1".to_owned(),
                    source_channel: Some("consult-1".to_owned()),
                    reason: reason.to_owned(),
                })
            );
        }
        let bare = event(
            "RecordingSourceRemoved",
            serde_json::json!({"recording_id": "rec-1", "reason": "unknown"}),
        );
        assert!(matches!(
            input_for(&bare, "channel-1"),
            Some(CallInput::RecordingSourceRemoved {
                source_channel: None,
                ..
            })
        ));
        // The control: a payload that is not an object is not read as a removal.
        assert_eq!(
            input_for(
                &event("RecordingSourceRemoved", serde_json::json!("nonsense")),
                "channel-1"
            ),
            None
        );
    }

    /// The consult's place in the file, as the control client is asked for it: the caller's own direction is
    /// untouched, both of the consult's go on the right, and the hold audio is muted. A placement that is
    /// not muted must not ask for the mute, which is the control for the one that is.
    #[test]
    fn the_consults_placement_is_asked_of_the_client_as_both_directions_on_the_right_and_muted() {
        assert_eq!(
            source_options(SourcePlacement::CONSULT),
            SourceOptions::default()
                .ingress(SourceInput::Right)
                .egress(SourceInput::Right)
                .mute_owner_egress()
        );
        assert_eq!(
            source_options(SourcePlacement {
                ingress: RecordedSide::Left,
                egress: RecordedSide::None,
                mute_owner_egress: false,
            }),
            SourceOptions::default().ingress(SourceInput::Left)
        );
    }

    /// A phone pressing transfer reaches the flow's side through the mapping the rail really uses.
    ///
    /// **This is the test that stops the arm being lost in a merge, and it exists because nothing else
    /// would notice.** The actor's own transfer tests script a `CallInput::TransferRequested` straight
    /// into the mailbox, so they pass identically with this arm deleted — the fault this function's doc
    /// comment describes, in a third shape. Driven through `event()` so it exercises the wire name, the
    /// variant it parses to and the arm, rather than any one of the three.
    #[test]
    fn a_phone_pressing_transfer_reaches_the_flow_through_the_mapping_the_rail_really_uses() {
        // Upstream's own `TransferRequestedPayload` field names: `refer_to`, `replaces`, `from_tag`,
        // and — since siphon-sip 1.13.0 and SDK 0.8.0 — `referrer_leg` and `referrer_sip_call_id`.
        let blind = event(
            "TransferRequested",
            serde_json::json!({
                "refer_to": "sip:203@office.test",
                "from_tag": "caller-tag",
                "referrer_leg": "a",
            }),
        );
        assert!(
            !matches!(blind.kind, SipEvent::Other(_)),
            "TransferRequested is a typed event in the pinned SDK"
        );
        assert_eq!(
            input_for(&blind, "channel-1"),
            Some(CallInput::TransferRequested(crate::transfer::Requested {
                refer_to: "sip:203@office.test".to_owned(),
                attended: false,
                from_tag: Some("caller-tag".to_owned()),
                leg: crate::transfer::ReferrerLeg::Caller,
                dialog: None,
            })),
            "a REFER must reach the actor, or the phone waits out the decision deadline for a 603 \
             nobody decided"
        );

        // **The transfer an office actually makes, and the fields that make it authorisable.** A phone
        // handing on a call it ANSWERED is a B-leg REFER: it arrives on the caller's channel, says so
        // with `referrer_leg: "b"`, and names its own dialog's Call-ID — which is the only thing that
        // says which of the call's legs asked. Read as the caller's it would be authorised against the
        // registration of a party that is not it, so both fields are asserted rather than the event
        // merely arriving.
        let answered = event(
            "TransferRequested",
            serde_json::json!({
                "refer_to": "sip:+15550199@office.test",
                "from_tag": "phone-tag",
                "referrer_leg": "b",
                "referrer_sip_call_id": "b-leg-7@siphon",
            }),
        );
        assert_eq!(
            input_for(&answered, "channel-1"),
            Some(CallInput::TransferRequested(crate::transfer::Requested {
                refer_to: "sip:+15550199@office.test".to_owned(),
                attended: false,
                from_tag: Some("phone-tag".to_owned()),
                leg: crate::transfer::ReferrerLeg::Dialled,
                dialog: Some("b-leg-7@siphon".to_owned()),
            })),
            "a REFER from the party the call was connected to must arrive as that party's"
        );

        // A siphon-sip that predates the field reads as the caller's, which is what every REFER that
        // could reach a controller before 1.13.0 was.
        let Some(CallInput::TransferRequested(old)) = input_for(
            &event(
                "TransferRequested",
                serde_json::json!({"refer_to": "sip:203@office.test"}),
            ),
            "channel-1",
        ) else {
            panic!("a payload without a referrer leg must still reach the actor");
        };
        assert_eq!(old.leg, crate::transfer::ReferrerLeg::Caller);

        // A Refer-To carrying a Replaces is the same event and a different transfer, and the one field
        // that says so is read rather than the triple, which no arm can act on.
        let attended = event(
            "TransferRequested",
            serde_json::json!({
                "refer_to": "sip:203@office.test",
                "from_tag": "caller-tag",
                "replaces": {
                    "call_id": "consult@office.test",
                    "from_tag": "their-tag",
                    "to_tag": "our-tag"
                }
            }),
        );
        let Some(CallInput::TransferRequested(requested)) = input_for(&attended, "channel-1")
        else {
            panic!("an attended REFER must reach the actor too");
        };
        assert!(requested.attended, "the Replaces must be seen");

        // And one that cannot be read is still delivered, because the phone is waiting either way: a
        // transfer naming nobody, which the actor declines at once rather than leaving to the deadline.
        let unreadable = event("TransferRequested", serde_json::json!({"nothing": true}));
        assert_eq!(
            input_for(&unreadable, "channel-1"),
            Some(CallInput::TransferRequested(crate::transfer::Requested {
                refer_to: String::new(),
                attended: false,
                from_tag: None,
                leg: crate::transfer::ReferrerLeg::Caller,
                dialog: None,
            })),
            "an unreadable transfer request must still be answered"
        );
    }

    /// The two arguments a transfer to a carrier carries that a `dial` to one carries, and nothing
    /// else: the trunk's next hop and the identity the organisation's outbound flow chose.
    ///
    /// **Without them siphon-sip builds the new leg from the referring phone's own INVITE**, which
    /// presents that phone's extension to the carrier and leaves the route to whatever the request URI
    /// resolves to — the fault that made calls out fail until the trunk identity was settled per
    /// branch, arriving by a second door. So this asserts the frame rather than that the verb was sent.
    #[test]
    fn a_transfer_out_presents_the_trunks_own_identity_and_leaves_by_the_trunk() {
        let leg = OutboundLeg {
            credentials: None,
            carrier_media: trunks::CarrierMedia::Plain,
            relay: None,
            uri: "sip:+15550199@carrier.test".to_owned(),
            next_hop: "sip:carrier.test:5060;transport=udp".to_owned(),
            from: Some("sip:account@carrier.test".to_owned()),
            p_asserted_identity: Some("sip:+15550123@office.test".to_owned()),
            headers: vec![("X-Reason".to_owned(), "transfer".to_owned())],
            whatsapp: false,
        };
        let dial = transfer_dial_to_a_carrier(&leg);
        assert_eq!(dial.next_hop.as_deref(), Some(leg.next_hop.as_str()));
        assert_eq!(dial.from, leg.from);
        assert_eq!(dial.p_asserted_identity, leg.p_asserted_identity);
        assert_eq!(dial.headers, leg.headers);
        // Nothing invented beside them: an `{aor}` would be refused with a `next_hop`, and a privacy
        // token anonymises the `From` the carrier keys on — a withheld caller rides a header instead,
        // which is already in `headers` above because `outbound_leg` put it there.
        assert_eq!(dial.privacy, None);
        assert_eq!(dial.number_policy, None);
        assert_eq!(dial.format, None);
    }

    /// A transfer to one of our own phones names the party being handed over, at the organisation's
    /// own domain, and never a next hop: an `{aor}` is reached over the flow its phone registered on,
    /// and siphon-sip refuses the two together.
    #[test]
    fn a_transfer_to_a_phone_names_the_caller_and_no_next_hop() {
        let presented = PresentedCaller::at("+15550142", "Test Caller", "office.test")
            .expect("the number is writable");
        let dial = transfer_dial_to_a_phone(Some(&presented));
        assert_eq!(dial.from.as_deref(), Some("sip:+15550142@office.test"));
        assert_eq!(dial.from_display.as_deref(), Some("Test Caller"));
        assert_eq!(dial.next_hop, None);
        assert_eq!(dial.p_asserted_identity, None);
        // A caller whose number cannot be written into a URI names nobody, and siphon-sip's own
        // presentation is then the better answer than one built from a guess.
        assert_eq!(transfer_dial_to_a_phone(None), TransferDial::default());
    }

    /// A carrier leg of a trunk with `account`, at one carrier host and port shared by every trunk of it.
    fn leg_with_account(account: Option<(&str, &str, Option<&str>)>) -> OutboundLeg {
        OutboundLeg {
            credentials: account.map(|(username, password, realm)| {
                siphon_pbx_core::trunks::DigestAccount {
                    username: username.to_owned(),
                    password: password.to_owned(),
                    realm: realm.map(str::to_owned),
                }
            }),
            ..carrier_leg(trunks::CarrierMedia::Plain)
        }
    }

    fn targets_of(legs: &[OutboundLeg]) -> Vec<serde_json::Value> {
        outbound_arguments(
            legs,
            CallerOrigin::RegisteredPhone,
            false,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        )["targets"]
            .as_array()
            .cloned()
            .expect("a dial names its targets")
    }

    /// Two organisations whose trunks share one carrier host and port, each with its own account: the call out
    /// of each carries its own trunk's `credentials` on its target, the realm only where the trunk stores one,
    /// and a trunk that authenticates by address carries none.
    #[test]
    fn a_call_out_carries_its_own_trunks_account_where_an_address_trunk_carries_none() {
        let targets = targets_of(&[
            leg_with_account(Some(("first-account", "first-secret", None))),
            leg_with_account(Some((
                "second-account",
                "second-secret",
                Some("carrier.example"),
            ))),
            leg_with_account(None),
        ]);
        assert_eq!(
            targets[0]["credentials"],
            serde_json::json!({"username": "first-account", "password": "first-secret"})
        );
        assert_eq!(
            targets[1]["credentials"],
            serde_json::json!({
                "username": "second-account",
                "password": "second-secret",
                "realm": "carrier.example"
            })
        );
        assert_eq!(targets[0]["uri"], targets[1]["uri"], "one carrier host");
        assert_eq!(targets[0]["next_hop"], targets[1]["next_hop"]);
        assert!(targets[2].get("credentials").is_none(), "{}", targets[2]);
    }

    /// A phone's transfer out names the trunk's account on the new leg, in the client's redacting type, and
    /// one by address names none.
    #[test]
    fn a_transfer_out_carries_its_trunks_account_and_never_prints_the_password() {
        let dial = transfer_dial_to_a_carrier(&leg_with_account(Some((
            "account",
            "do-not-print",
            Some("carrier.example"),
        ))));
        assert_eq!(
            dial.credentials,
            Some(
                siphon_control_client::Credentials::new("account", "do-not-print")
                    .realm("carrier.example")
            )
        );
        let rendered = format!("{dial:?}");
        assert!(!rendered.contains("do-not-print"), "{rendered}");
        assert!(rendered.contains("account"), "the control: {rendered}");
        assert_eq!(
            transfer_dial_to_a_carrier(&leg_with_account(None)).credentials,
            None
        );
    }

    #[test]
    fn the_tee_events_reach_the_flow_through_the_mapping_and_not_only_as_typed_variants() {
        // **The third instance of the same trap, pinned before it bites rather than after.** The bridge
        // events were reached for as opaque names and matched nothing; the dial events were reached for
        // that way and stopped matching when 0.7.0 typed them. These two are typed today, and the arms
        // for them are driven here through `input_for` rather than asserted as name parses — because the
        // actor tests script `CallInput::TeeAttached` / `TeeEnded` straight into the mailbox and would
        // pass with both arms deleted.
        //
        // What it would cost: the attach line carries `channels`, which is the only thing that says
        // whether a copy can tell the two speakers apart, and the end line carries `frames_sent`, which
        // is the only independent evidence anywhere that the copy carried audio. Lose the arms and a tee
        // that streamed nothing reads exactly like one that worked.
        for (name, expected) in [
            ("WsTeeStarted", SipEvent::WsTeeStarted),
            ("WsTeeEnded", SipEvent::WsTeeEnded),
        ] {
            let kind = SipEvent::from(name);
            assert_eq!(kind, expected, "{name} is a typed event");
            assert!(
                !matches!(kind, SipEvent::Other(_)),
                "{name} must not be reached for as an opaque name"
            );
        }

        // The shape the engine reports for a copy of the conversation: both legs, interleaved. The field
        // names are upstream's own `WsTeeStartedPayload`.
        let started = event(
            "WsTeeStarted",
            serde_json::json!({
                "from_tag": "1SIPpTag001",
                "stream_id": "tee-b2b-1@siphon",
                "ws_uri": "ws://127.0.0.1:9200/calls",
                "direction": "both",
                "channels": 2,
                "sample_rate": 8000,
            }),
        );
        assert_eq!(
            input_for(&started, "channel-1"),
            Some(CallInput::TeeAttached {
                stream_id: "tee-b2b-1@siphon".to_owned(),
                direction: "both".to_owned(),
                channels: 2,
                sample_rate: 8_000,
            }),
            "a WsTeeStarted must reach the adapter with the shape the engine settled on"
        );

        // And the end, with the counters. `frames_sent` is an `Option` upstream, so a frame that omits it
        // must read as zero rather than as "unknown": an absent count is not evidence of audio.
        let ended = event(
            "WsTeeEnded",
            serde_json::json!({
                "from_tag": "1SIPpTag001",
                "stream_id": "tee-b2b-1@siphon",
                "reason": "detached",
                "unexpected": false,
                "frames_sent": 349,
                "frames_dropped": 0,
            }),
        );
        assert_eq!(
            input_for(&ended, "channel-1"),
            Some(CallInput::TeeEnded {
                stream_id: "tee-b2b-1@siphon".to_owned(),
                reason: "detached".to_owned(),
                unexpected: false,
                frames_sent: 349,
                frames_dropped: 0,
            })
        );
        let silent = event(
            "WsTeeEnded",
            serde_json::json!({"stream_id": "tee-b2b-1@siphon", "reason": "transport_error",
                               "unexpected": true}),
        );
        assert_eq!(
            input_for(&silent, "channel-1"),
            Some(CallInput::TeeEnded {
                stream_id: "tee-b2b-1@siphon".to_owned(),
                reason: "transport_error".to_owned(),
                unexpected: true,
                frames_sent: 0,
                frames_dropped: 0,
            }),
            "a copy that ended unexpectedly with no counts reads as zero frames, not as unknown"
        );
    }

    /// The split's events are driven through `input_for` for the reason the tee's are: the actor tests script
    /// `CallInput::TranslationStarted` / `TranslationEnded` straight into the mailbox and would pass with both
    /// arms deleted. The payloads are the shapes siphon-sip publishes, and `isolated` is carried as the engine
    /// said it because it decides whether the call is silent.
    #[test]
    fn the_split_events_reach_the_adapter_with_the_mapping_and_the_isolation_flag() {
        let started = event(
            "WsSplitStarted",
            serde_json::json!({
                "from_tag": "1SIPpTag001",
                "stream_id": "split-pair-1",
                "ws_uri": "wss://translate.example.com/call",
                "sample_rate": 16000,
                "channels": [
                    {"channel": 0, "party": "offerer", "sip_call_id": "caller@example.com"},
                    {"channel": 1, "party": "answerer", "sip_call_id": "carrier-leg@siphon"},
                ],
            }),
        );
        let Some(CallInput::TranslationStarted {
            stream_id,
            channels,
        }) = input_for(&started, "channel-1")
        else {
            panic!("a WsSplitStarted must reach the adapter");
        };
        assert_eq!(stream_id, "split-pair-1");
        assert_eq!(channels.len(), 2);
        assert_eq!(channels[0].party, "offerer");
        assert_eq!(
            channels[0].sip_call_id.as_deref(),
            Some("caller@example.com")
        );
        assert_eq!(
            channels[1].sip_call_id.as_deref(),
            Some("carrier-leg@siphon")
        );

        // Both sides of the flag, so a mapping that read it as constant would fail one of them.
        for (reason, isolated) in [("ws_closed", true), ("detached", false)] {
            let ended = event(
                "WsSplitEnded",
                serde_json::json!({
                    "from_tag": "1SIPpTag001",
                    "stream_id": "split-pair-1",
                    "reason": reason,
                    "isolated": isolated,
                }),
            );
            assert_eq!(
                input_for(&ended, "channel-1"),
                Some(CallInput::TranslationEnded {
                    stream_id: "split-pair-1".to_owned(),
                    reason: reason.to_owned(),
                    isolated,
                })
            );
        }
    }

    /// A transfer completing is announced as `PeerReplaced` and not as a bridge (siphon-sip 1.21.0,
    /// `src/dispatcher/b2bua/transfer.rs`), so it has its own input: it is what tells a call whose split
    /// siphon-sip took down that its pair is re-formed. Driven through `input_for` for the usual reason.
    #[test]
    fn a_completed_transfer_reaches_the_adapter_as_its_own_input() {
        let replaced = event(
            "PeerReplaced",
            serde_json::json!({
                "target_sip_call_id": "target-leg@siphon",
                "replaced_leg_released": true,
                "origin": "refer",
            }),
        );
        assert_eq!(
            input_for(&replaced, "channel-1"),
            Some(CallInput::PeerReplaced {
                target_sip_call_id: "target-leg@siphon".to_owned(),
                origin: "refer".to_owned(),
            })
        );
    }

    /// A replacement that did not happen, in the shape siphon-sip emits it (`transfer_fork.rs`: `status`,
    /// `call_kept`, `origin`): a desk phone's blind transfer whose target refused (486), whose target never
    /// answered (408), and one whose payload cannot be read, which is no input and not a panic.
    #[test]
    fn a_failed_transfer_reaches_the_adapter_as_its_own_input() {
        for (status, call_kept) in [(486, true), (408, true), (503, false)] {
            let failed = event(
                "ReplaceFailed",
                serde_json::json!({
                    "status": status,
                    "call_kept": call_kept,
                    "origin": "refer",
                }),
            );
            assert_eq!(
                input_for(&failed, "channel-1"),
                Some(CallInput::ReplaceFailed {
                    status,
                    call_kept,
                    origin: "refer".to_owned(),
                }),
                "status {status}"
            );
        }
        let siphon_decided = event(
            "ReplaceFailed",
            serde_json::json!({"status": 486, "call_kept": true, "origin": "siphon"}),
        );
        assert_eq!(
            input_for(&siphon_decided, "channel-1"),
            Some(CallInput::ReplaceFailed {
                status: 486,
                call_kept: true,
                origin: "siphon".to_owned(),
            }),
            "the origin travels so the actor can leave a replacement it did not ask for alone"
        );
        let unreadable = event("ReplaceFailed", serde_json::json!({"status": "busy"}));
        assert_eq!(input_for(&unreadable, "channel-1"), None);
    }

    #[test]
    fn an_event_this_release_does_not_act_on_is_ignored_and_never_ends_the_call() {
        // siphon-sip 1.12.0 and siphon-control-client 0.7.0 send two channel events this release has no
        // use for: the engine's `MediaStarted` and its `MediaSummary`. Neither may be read as an end, a
        // failure or anything else — a newer peer sending something unknown must not disturb a call.
        // Asserted through `input_for` rather than by reading the fallback arm, because the fault being
        // guarded is a *mismatch*, which reads as fine in the source either way.
        //
        // `MediaSummary` is the sharper of the two: siphon-sip pushes it up to 30 s AFTER `StasisEnd`,
        // under the channel id the call had, so it lands on a call that has already finished.
        for (name, payload) in [
            (
                "MediaStarted",
                serde_json::json!({"leg": "near", "sip_call_id": "a-leg@siphon"}),
            ),
            (
                "MediaSummary",
                serde_json::json!({"legs": [{"leg": "near", "packets_in": 327}]}),
            ),
        ] {
            let unused = event(name, payload);
            assert!(
                !matches!(unused.kind, SipEvent::Other(_)),
                "{name} is one of 0.7.0's typed events"
            );
            assert_eq!(
                input_for(&unused, "channel-1"),
                None,
                "{name} must mean nothing to the flow, not an end and not a failure"
            );
        }
    }

    #[test]
    fn the_engines_offerer_is_the_caller_and_its_answerer_the_callee() {
        use crate::actor::TookParty;
        use siphon_control_client::proto::ws_bridge::BridgeParty;
        assert_eq!(
            took_party(BridgeParty::Offerer),
            TookParty::Named(JoinParty::Caller)
        );
        assert_eq!(
            took_party(BridgeParty::Answerer),
            TookParty::Named(JoinParty::Callee)
        );
        assert_eq!(took_party(BridgeParty::Unknown), TookParty::Unrecognised);
        // The inverse of what a take-over sends, so the word sent and the word read back are one mapping.
        for party in [JoinParty::Caller, JoinParty::Callee] {
            let read_back: BridgeParty =
                serde_json::from_value(serde_json::json!(engine_party(party)))
                    .expect("the engine's word");
            assert_eq!(took_party(read_back), TookParty::Named(party));
        }
    }

    #[test]
    fn only_a_bridge_that_died_on_a_live_call_reaches_the_flow() {
        // `unexpected` on the event is `reason != detached`, so it is true for `call_ended` as well — and
        // acting on that would race the call's own end and record a caller's hang-up as a bot failure.
        assert_eq!(bridge_ended("detached"), None, "this side asked for it");
        assert_eq!(
            bridge_ended("call_ended"),
            None,
            "the call's own end is already on its way"
        );
        for reason in [
            "server_closed",
            "server_stopped",
            "transport_error",
            "restored",
        ] {
            let input = bridge_ended(reason).unwrap_or_else(|| panic!("{reason} reaches the flow"));
            let CallInput::VoiceBotGone { reason: said } = input else {
                panic!("{reason} is the bot going away");
            };
            assert!(
                !said.contains(&format!("({reason})")),
                "{reason} is said in words, not as the unknown-reason fallback: {said}"
            );
        }
        // A reason this build has never heard of still ends the call's audio, so it still reaches the
        // flow rather than being swallowed.
        let unknown =
            bridge_ended("something_new").expect("an unknown reason still reaches the flow");
        assert!(matches!(unknown, CallInput::VoiceBotGone { .. }));
    }

    #[test]
    fn a_dial_failure_maps_to_the_right_ring_outcome() {
        use serde_json::json;
        assert_eq!(
            dial_failed(&json!({ "code": 408, "reason": "timeout", "timed_out": true })),
            Some(CallInput::RingNoAnswer)
        );
        assert_eq!(
            dial_failed(&json!({ "code": 486, "reason": "Busy Here", "timed_out": false })),
            Some(CallInput::RingBusy)
        );
        assert_eq!(
            dial_failed(&json!({ "code": 480, "reason": "Unavailable", "timed_out": false })),
            Some(CallInput::RingUnavailable { code: Some(480) })
        );
        // No registered contact reads as unreachable.
        assert_eq!(
            dial_failed(&json!({ "code": 404, "reason": "no contact", "timed_out": false })),
            Some(CallInput::RingUnavailable { code: Some(404) }),
            "the far end's own answer is kept, for a flow that relays it"
        );
    }

    /// The phones a bridge dial was ringing, cancelled because the caller hung up, are not a ring that
    /// failed: nothing reaches the flow, and the call's own `StasisEnd` ends it at the ring.
    ///
    /// Driven by the wire name through `input_for`, in the shape siphon-sip's `dial_failed_payload`
    /// builds (`src/control/sip_adapter/dial_bridge.rs`, 1.22.2). The positive control beside it is the
    /// same payload with another cause, which must still take the ring's unavailable port: without it a
    /// mapping that dropped every bridge dial's failure would pass.
    #[test]
    fn a_dial_the_caller_hung_up_on_reaches_no_port() {
        let payload = |cause: &str| {
            serde_json::json!({
                "code": 487,
                "reason": "Request Terminated",
                "cause": cause,
                "timed_out": false,
                "branches": [{"leg_id": "leg-1", "outcome": "cancelled", "code": 487}],
            })
        };
        assert_eq!(
            input_for(&event("DialFailed", payload("caller_hangup")), "channel-1"),
            None,
            "a caller who hung up while the phones rang took the ring's unavailable port"
        );
        assert_eq!(
            input_for(&event("DialFailed", payload("rejected")), "channel-1"),
            Some(CallInput::RingUnavailable { code: Some(487) }),
            "a bridge dial that failed for any other reason must still reach the ring's port"
        );
    }

    #[test]
    fn a_branch_on_its_way_out_is_named_by_its_leg_and_its_own_call_id() {
        // The payload siphon-sip's reference documents for `DialBranch`, field for field.
        let parsed = branch(
            DIAL_BRANCH,
            &serde_json::json!({
                "leg_id": "leg-1",
                "leg_sip_call_id": "b2b-9f1c@example.invalid",
                "target": "sip:201@192.0.2.10:5060",
                "aor": "sip:201@office.test",
            }),
        )
        .expect("a branch");
        assert_eq!(
            parsed,
            Branch {
                leg_id: "leg-1".to_owned(),
                sip_call_id: "b2b-9f1c@example.invalid".to_owned(),
                target: "sip:201@192.0.2.10:5060".to_owned(),
                aor: Some("sip:201@office.test".to_owned()),
                ended: None,
            },
            "a branch just created has no outcome yet"
        );
    }

    #[test]
    fn a_branch_that_answered_names_the_phone_that_picked_up() {
        let parsed = branch(
            DIAL_ANSWERED,
            &serde_json::json!({
                "leg_id": "leg-3",
                "leg_sip_call_id": "b2b-4d2a@example.invalid",
                "target": "sip:203@192.0.2.12:5060",
                "aor": "sip:203@office.test",
                "code": 200,
            }),
        )
        .expect("a branch");
        assert_eq!(parsed.aor.as_deref(), Some("sip:203@office.test"));
        assert_eq!(
            parsed.ended,
            Some(BranchEnd {
                outcome: LegOutcome::Answered,
                code: Some(200),
                reason: None,
            }),
            "an answer carries no cause of its own: the event is the cause"
        );
    }

    #[test]
    fn each_reason_a_branch_can_fail_reads_as_itself() {
        // The four `cause` values siphon-sip sends, each with the code it sends them with. `cancelled` is
        // the one that matters most on a ring group: it is siphon-sip stopping a phone because another
        // answered, which is nothing like the far end declining.
        for (cause, code, expected) in [
            ("rejected", 486u16, LegOutcome::Rejected),
            ("timeout", 408, LegOutcome::Timeout),
            ("cancelled", 487, LegOutcome::Cancelled),
            ("unsent", 503, LegOutcome::Unsent),
        ] {
            let parsed = branch(
                DIAL_BRANCH_FAILED,
                &serde_json::json!({
                    "leg_id": "leg-1",
                    "leg_sip_call_id": "b2b-9f1c@example.invalid",
                    "target": "sip:201@192.0.2.10:5060",
                    "code": code,
                    "reason": "Because",
                    "cause": cause,
                }),
            )
            .expect("a branch");
            assert_eq!(
                parsed.ended,
                Some(BranchEnd {
                    outcome: expected,
                    code: Some(code),
                    reason: Some("Because".to_owned()),
                }),
                "{cause}"
            );
            assert_eq!(parsed.aor, None, "a raw URI target names no phone");
        }
    }

    #[test]
    fn a_branch_cancelled_because_another_answered_is_not_a_refusal() {
        // The pair a ring group produces, and the whole reason the cause is recorded: 487 from siphon-sip
        // cancelling a phone reads differently from 486 the phone itself sent.
        let cancelled = branch(
            DIAL_BRANCH_FAILED,
            &serde_json::json!({"leg_id": "leg-1", "leg_sip_call_id": "b2b-1@example.invalid",
                                "target": "sip:201@192.0.2.10:5060", "aor": "sip:201@office.test",
                                "code": 487, "reason": "Request Terminated", "cause": "cancelled"}),
        )
        .expect("a branch");
        let declined = branch(
            DIAL_BRANCH_FAILED,
            &serde_json::json!({"leg_id": "leg-2", "leg_sip_call_id": "b2b-2@example.invalid",
                                "target": "sip:202@192.0.2.11:5060", "aor": "sip:202@office.test",
                                "code": 486, "reason": "Busy Here", "cause": "rejected"}),
        )
        .expect("a branch");
        assert_ne!(
            cancelled.ended.as_ref().map(|ended| ended.outcome),
            declined.ended.as_ref().map(|ended| ended.outcome)
        );
        assert_eq!(
            cancelled.ended.map(|ended| ended.outcome),
            Some(LegOutcome::Cancelled)
        );
        assert_eq!(
            declined.ended.map(|ended| ended.outcome),
            Some(LegOutcome::Rejected)
        );
    }

    #[test]
    fn a_reason_this_release_does_not_know_still_keeps_the_leg() {
        // A newer siphon-sip naming a cause that did not exist here. The leg was real and its Call-ID
        // still reaches its traffic, so it is kept — and not called a rejection, which would put words in
        // the far end's mouth.
        let parsed = branch(
            DIAL_BRANCH_FAILED,
            &serde_json::json!({"leg_id": "leg-1", "leg_sip_call_id": "b2b-1@example.invalid",
                                "target": "sip:201@192.0.2.10:5060",
                                "code": 480, "reason": "Something New", "cause": "diverted"}),
        )
        .expect("a branch");
        assert_eq!(
            parsed.ended.map(|ended| ended.outcome),
            Some(LegOutcome::Unrecognised)
        );
    }

    #[test]
    fn a_branch_event_that_names_no_leg_is_not_kept_as_one() {
        // Without the Call-ID there is no way back to the leg's traffic, so the row would be a phone the
        // console can say nothing about. The positive control is the test above: the same event with both
        // fields does parse.
        for payload in [
            serde_json::json!({"leg_sip_call_id": "b2b-1@example.invalid", "target": "sip:201@a.test"}),
            serde_json::json!({"leg_id": "leg-1", "target": "sip:201@a.test"}),
            serde_json::json!({"leg_id": "", "leg_sip_call_id": "", "target": "sip:201@a.test"}),
            serde_json::json!({}),
        ] {
            assert_eq!(branch(DIAL_BRANCH, &payload), None, "{payload}");
        }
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

    // ── Microsoft Teams ─────────────────────────────────────────────────────────────────────────

    const TRUNK: &str = "office.sbc.example.test";

    /// Microsoft's three proxies, in order.
    fn microsoft() -> Vec<(String, u16)> {
        ["sip", "sip2", "sip3"]
            .map(|name| (format!("{name}.pstnhub.microsoft.com"), 5061))
            .to_vec()
    }

    fn teams_leg(number: &str, verify_server: bool) -> RingTarget {
        RingTarget::Teams(
            TeamsLeg::new(
                number,
                &microsoft(),
                TRUNK,
                PresentedCaller::at("+15550142", "Test Caller", TRUNK),
                verify_server,
            )
            .expect("three proxies"),
        )
    }

    fn teams_user(number: &str) -> RingTarget {
        teams_leg(number, false)
    }

    /// A transfer's new leg to a Teams user goes through Microsoft's first proxy, presents the derived
    /// trunk as the Contact host, and shows the party handed over as a ring would, anonymous with
    /// `Privacy: id` when that party asked to be withheld.
    #[test]
    fn a_transfer_to_a_teams_user_goes_through_microsoft_as_the_derived_trunk() {
        let leg = |withheld: bool| {
            TeamsLeg::new(
                "+15550101",
                &microsoft(),
                TRUNK,
                PresentedCaller::at("+15550142", "Test Caller", TRUNK),
                false,
            )
            .expect("three proxies")
            .withholding_the_caller(withheld)
        };
        assert_eq!(
            transfer_dial_to_teams(&leg(false)),
            TransferDial {
                next_hop: Some("sip:sip.pstnhub.microsoft.com:5061;transport=tls".to_owned()),
                from: Some("sip:+15550142@office.sbc.example.test".to_owned()),
                from_display: Some("Test Caller".to_owned()),
                p_asserted_identity: Some("sip:+15550142@office.sbc.example.test".to_owned()),
                contact_host: Some(TRUNK.to_owned()),
                ..TransferDial::default()
            }
        );
        let withheld = transfer_dial_to_teams(&leg(true));
        let anonymous = PresentedCaller::withheld();
        assert_eq!(withheld.from, Some(anonymous.uri));
        assert_eq!(withheld.from_display, Some(anonymous.display));
        assert_eq!(
            withheld.p_asserted_identity.as_deref(),
            Some("sip:+15550142@office.sbc.example.test"),
            "the real number stays asserted to the trusted next hop"
        );
        assert_eq!(
            withheld.headers,
            vec![("Privacy".to_owned(), "id".to_owned())]
        );
        assert_eq!(withheld.contact_host.as_deref(), Some(TRUNK));
    }

    /// The `dial` target toward `number` through `proxy` (`sip`, `sip2`, `sip3`), as a connecting ring from
    /// a carrier sends it.
    fn teams_branch(number: &str, proxy: &str) -> serde_json::Value {
        serde_json::json!({
            "uri": format!("sip:{number}@{proxy}.pstnhub.microsoft.com;user=phone"),
            "to": format!("sip:{number}@{proxy}.pstnhub.microsoft.com;user=phone"),
            "next_hop": format!("sip:{proxy}.pstnhub.microsoft.com:5061;transport=tls"),
            "contact_host": TRUNK,
            "from": "sip:+15550142@office.sbc.example.test",
            "from_display": "Test Caller",
            "p_asserted_identity": "sip:+15550142@office.sbc.example.test",
            "profile": siphon_pbx_core::siphon_sip::TEAMS_PROFILE,
            "reroute_after_progress": false,
        })
    }

    /// A caller who withheld is anonymous in From with `Privacy: id` on a Teams leg, the real number kept in
    /// `P-Asserted-Identity`; the same leg for a caller who did not is the control.
    #[test]
    fn a_teams_leg_for_a_caller_who_withheld_is_anonymous_in_from_and_asserts_the_real_number() {
        let leg = |withheld: bool| {
            let RingTarget::Teams(leg) = teams_user("+15550101") else {
                panic!("a Teams leg")
            };
            let RingTarget::Teams(leg) = RingTarget::Teams(leg.withholding_the_caller(withheld))
            else {
                panic!("a Teams leg")
            };
            teams_target(
                &leg,
                leg.first_hop(),
                WhenAnswered::ConnectTheWaitingCaller,
                CallerOrigin::Elsewhere,
            )
        };
        let withheld = leg(true);
        assert_eq!(withheld["from"], "sip:anonymous@anonymous.invalid");
        assert_eq!(
            withheld["p_asserted_identity"],
            "sip:+15550142@office.sbc.example.test"
        );
        assert_eq!(withheld["headers"], serde_json::json!({ "Privacy": "id" }));
        let shown = leg(false);
        assert_eq!(shown["from"], "sip:+15550142@office.sbc.example.test");
        assert_eq!(shown["headers"], serde_json::Value::Null);
    }

    /// **A Teams user rung alone is hunted down Microsoft's proxies in order, and never rung twice**: one
    /// target per proxy, sequential, each a telephone number at its proxy, sent to it over TLS, presenting
    /// the organisation's derived trunk as its Contact host and the caller in From and P-Asserted-Identity,
    /// and each with `reroute_after_progress: false` — so once a proxy has rung the person, a busy or a ring
    /// timeout ends the ring there rather than ringing them again through the next proxy.
    #[test]
    fn a_teams_user_rung_alone_is_hunted_down_microsofts_proxies_without_being_rung_twice() {
        let arguments = ring_arguments(
            &[teams_user("+15550101")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(arguments["strategy"], "sequential");
        assert_eq!(
            arguments["targets"],
            serde_json::json!([
                teams_branch("+15550101", "sip"),
                teams_branch("+15550101", "sip2"),
                teams_branch("+15550101", "sip3"),
            ])
        );
        assert_eq!(
            arguments["profile"],
            siphon_pbx_core::siphon_sip::TEAMS_PROFILE
        );
        // A connecting dial's legs carry the caller's own offer; siphon-sip refuses `offer` on one.
        assert!(arguments.get("offer").is_none());
        // Nothing asks for verification unless the deployment named Microsoft's authority.
        assert!(
            arguments["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .all(
                    |target| target.get("verify_server").is_none() && target.get("offer").is_none()
                ),
            "{arguments}"
        );
    }

    /// Several Teams users at once are rung in parallel, each through the first proxy alone: a parallel
    /// dial cannot nest a hunt inside one of its targets.
    #[test]
    fn several_teams_users_are_rung_at_once_each_through_the_first_proxy() {
        let arguments = ring_arguments(
            &[teams_user("+15550101"), teams_user("+15550102")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert_eq!(arguments["strategy"], "parallel");
        assert_eq!(
            arguments["targets"],
            serde_json::json!([
                teams_branch("+15550101", "sip"),
                teams_branch("+15550102", "sip"),
            ])
        );
    }

    /// **A ring can reach a Teams user and a desk phone at once**: one parallel dial, the phone under the
    /// dial's phone profile and the Teams user under the Teams profile named on its own target. The control
    /// is the phone's own target, which names no profile and so takes the dial's.
    #[test]
    fn a_ring_of_a_teams_user_and_a_phone_is_one_dial_each_target_with_its_own_profile() {
        use siphon_pbx_core::siphon_sip::{PHONE_PROFILE, PHONE_TO_TEAMS_PROFILE};
        for (caller, teams) in [
            (
                CallerOrigin::Elsewhere,
                siphon_pbx_core::siphon_sip::TEAMS_PROFILE,
            ),
            (CallerOrigin::RegisteredPhone, PHONE_TO_TEAMS_PROFILE),
        ] {
            let arguments = ring_arguments(
                &[aor("sip:202@office.test"), teams_user("+15550101")],
                20_000,
                &[],
                None,
                WhenAnswered::ConnectTheWaitingCaller,
                caller,
                false,
            );
            assert_eq!(arguments["strategy"], "parallel");
            assert_eq!(arguments["profile"], PHONE_PROFILE);
            let targets = arguments["targets"].as_array().expect("targets");
            assert_eq!(targets.len(), 2, "{arguments}");
            assert_eq!(
                targets[0],
                serde_json::json!({"aor": "sip:202@office.test"})
            );
            assert_eq!(targets[1]["profile"], teams, "{arguments}");
            assert_eq!(
                targets[1]["uri"],
                "sip:+15550101@sip.pstnhub.microsoft.com;user=phone"
            );
        }
    }

    /// **An Arnacon app is rung beside a phone in one parallel dial, on a hop to siphon-sip's own engine**:
    /// its target names the app's URI as both Request-URI and `To`, shows it the caller as a phone is shown,
    /// and names the engine-to-engine profile ([`node_profile`]), because the app listener re-anchors the leg
    /// on an engine call of its own. A connecting dial offers it nothing (siphon-sip settles an app target's
    /// offer early itself); a bridging dial offers it early, as every other target. The phone beside it is
    /// unchanged.
    #[test]
    fn an_app_is_rung_beside_a_phone_on_a_hop_to_the_app_listener() {
        use siphon_pbx_core::siphon_sip::{PHONE_PROFILE, PHONE_TO_TRUNK_TO_NODE_PROFILE};
        let app = "sip:alice.example.global@app.example.test";
        let presented = PresentedCaller::at("+15550142", "Test Caller", "office.test")
            .expect("a presentable caller");
        for (when_answered, early) in [
            (WhenAnswered::ConnectTheWaitingCaller, false),
            (WhenAnswered::BridgeOntoTheCallersAnchor, true),
        ] {
            let arguments = ring_arguments(
                &[aor("sip:202@office.test"), RingTarget::App(app.to_owned())],
                20_000,
                &[],
                Some(&presented),
                when_answered,
                CallerOrigin::RegisteredPhone,
                false,
            );
            assert_eq!(arguments["strategy"], "parallel");
            assert_eq!(arguments["profile"], PHONE_PROFILE);
            let targets = arguments["targets"].as_array().expect("targets");
            assert_eq!(targets.len(), 2, "{arguments}");
            let mut expected = serde_json::json!({
                "uri": app,
                "to": app,
                "profile": PHONE_TO_TRUNK_TO_NODE_PROFILE,
                "from": presented.uri,
                "from_display": presented.display,
            });
            if early {
                expected["offer"] = serde_json::json!("early");
            }
            assert_eq!(targets[1], expected, "{arguments}");
            assert_eq!(targets[0]["aor"], "sip:202@office.test");
        }
    }

    /// **A bridging dial offers Teams and desk phones early**: a ring after a prompt and a queue's offer
    /// both send `offer: "early"` on every Teams target, because Direct Routing takes no INVITE without
    /// SDP, and on every phone, because a delayed offer sets a phone's media up twice and its first codec
    /// reached a carrier that never agreed to it ([`phone_target`]). The dial itself names none. The
    /// control is the same ring for a caller still waiting, a connecting dial, which offers nothing.
    #[test]
    fn a_bridging_dial_offers_every_teams_target_and_every_phone_early() {
        for when in [
            WhenAnswered::BridgeOntoTheCallersAnchor,
            WhenAnswered::BridgeWithoutARingback,
        ] {
            let alone = ring_arguments(
                &[teams_user("+15550101")],
                20_000,
                &[],
                None,
                when,
                CallerOrigin::Elsewhere,
                false,
            );
            let offers: Vec<&serde_json::Value> = alone["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .map(|target| &target["offer"])
                .collect();
            assert_eq!(offers, [&serde_json::json!("early"); 3], "{alone}");
            assert_eq!(alone["on_answer"], "bridge");
            let mixed = ring_arguments(
                &[aor("sip:202@office.test"), teams_user("+15550101")],
                20_000,
                &[],
                None,
                when,
                CallerOrigin::Elsewhere,
                false,
            );
            assert!(mixed.get("offer").is_none(), "{mixed}");
            assert_eq!(mixed["targets"][0]["offer"], "early", "{mixed}");
            assert_eq!(mixed["targets"][1]["offer"], "early", "{mixed}");
            let presented = PresentedCaller {
                uri: "sip:+15550100@office.test".to_owned(),
                display: "+15550100".to_owned(),
            };
            let phone = ring_arguments(
                &[aor("sip:202@office.test")],
                20_000,
                &[],
                Some(&presented),
                when,
                CallerOrigin::Elsewhere,
                false,
            );
            assert_eq!(
                phone["targets"][0],
                serde_json::json!({
                    "aor": "sip:202@office.test",
                    "from": "sip:+15550100@office.test",
                    "from_display": "+15550100",
                    "offer": "early",
                }),
                "{phone}"
            );
        }
        let connecting = ring_arguments(
            &[aor("sip:202@office.test"), teams_user("+15550101")],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert!(
            connecting["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .all(|target| target.get("offer").is_none()),
            "{connecting}"
        );
    }

    /// **A deployment that names Microsoft's authority has each Teams target verified**, and the desk phone
    /// beside it is left to siphon-sip's default.
    #[test]
    fn a_verifying_deployment_asks_for_the_proxys_certificate_to_be_checked_on_teams_targets_alone()
    {
        let arguments = ring_arguments(
            &[aor("sip:202@office.test"), teams_leg("+15550101", true)],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert!(arguments["targets"][0].get("verify_server").is_none());
        assert_eq!(arguments["targets"][1]["verify_server"], true);
        let alone = ring_arguments(
            &[teams_leg("+15550101", true)],
            20_000,
            &[],
            None,
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
            false,
        );
        assert!(
            alone["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .all(|target| target["verify_server"] == true),
            "{alone}"
        );
    }

    /// The names a branch of a Teams user can be reported by are its Request-URI through each proxy, so a
    /// branch that went through `sip2` is still traced to the extension it rang.
    #[test]
    fn a_teams_users_branch_is_known_by_its_request_uri_through_every_proxy() {
        let target = teams_user("+15550101");
        assert_eq!(
            target.keys(),
            [
                "sip:+15550101@sip.pstnhub.microsoft.com;user=phone",
                "sip:+15550101@sip2.pstnhub.microsoft.com;user=phone",
                "sip:+15550101@sip3.pstnhub.microsoft.com;user=phone",
            ]
        );
        assert_eq!(target.key(), target.keys()[0]);
        assert!(TeamsLeg::new("+15550101", &[], TRUNK, None, false).is_none());
    }

    /// siphon-sip's `caller_relaying` refusal (1.15.1, `dial_bridge.rs`), word for word as the control
    /// client hands it over, is told from every other `invalid_state`; the control is another
    /// `invalid_state` of the same verb, which is not.
    #[test]
    fn an_early_offer_refusal_is_told_from_siphon_sips_own_words() {
        let relaying = verb_error(ControlError::command(
            ControlErrorCode::InvalidState,
            "offer \"early\" needs the caller on a media session of its own, and this caller's \
                      relays to another party since an earlier bridge — dial with offer \"delayed\""
                .to_owned(),
        ));
        assert!(relaying.is_an_early_offer_refusal(), "{relaying:?}");
        let dialling = verb_error(ControlError::command(
            ControlErrorCode::InvalidState,
            "the caller already has phones ringing for it — cancel_dial them or wait for \
                      DialAnswered / DialFailed"
                .to_owned(),
        ));
        assert!(!dialling.is_an_early_offer_refusal(), "{dialling:?}");
    }

    /// The Teams ring's profile follows the caller: our phone behind NAT takes the hinted one, anybody
    /// else — a carrier, or another Teams user — the plain Teams profile. A ring of phones is unchanged.
    #[test]
    fn a_teams_rings_profile_follows_the_caller_and_a_phones_ring_is_unchanged() {
        use siphon_pbx_core::siphon_sip::{PHONE_PROFILE, PHONE_TO_TEAMS_PROFILE, TEAMS_PROFILE};
        let teams = [teams_user("+15550101")];
        for when in [
            WhenAnswered::ConnectTheWaitingCaller,
            WhenAnswered::BridgeOntoTheCallersAnchor,
        ] {
            assert_eq!(
                ring_profile(&teams, when, CallerOrigin::RegisteredPhone),
                Some(PHONE_TO_TEAMS_PROFILE)
            );
            assert_eq!(
                ring_profile(&teams, when, CallerOrigin::Elsewhere),
                Some(TEAMS_PROFILE)
            );
            for caller in [CallerOrigin::RegisteredPhone, CallerOrigin::Elsewhere] {
                assert_eq!(
                    ring_profile(&[aor("sip:201@office.test")], when, caller),
                    Some(PHONE_PROFILE)
                );
            }
        }
    }

    /// **A call from Teams is shown its organisation's derived trunk on every answer and every dial**, and
    /// any other call is shown nothing of the kind.
    #[test]
    fn a_teams_caller_is_presented_the_derived_trunk_on_its_answer_and_its_dials() {
        assert_eq!(
            answer_arguments(ANCHOR_PROFILE, None, Some(TRUNK)),
            serde_json::json!({"anchor": true, "profile": ANCHOR_PROFILE, "contact_host": TRUNK})
        );
        assert_eq!(
            answer_arguments(
                VOICE_BOT_PROFILE,
                Some("wss://bot.example.test/a"),
                Some(TRUNK)
            ),
            serde_json::json!({"anchor": true, "profile": VOICE_BOT_PROFILE,
                "ws_uri": "wss://bot.example.test/a", "contact_host": TRUNK})
        );
        // The control: the same answer for any other caller names no host, which is what the SDK's own
        // `answer_anchored` always sent.
        assert_eq!(
            answer_arguments(ANCHOR_PROFILE, None, None),
            serde_json::json!({"anchor": true, "profile": ANCHOR_PROFILE})
        );
        let mut dial = serde_json::json!({"targets": []});
        present_to_the_caller(&mut dial, Some(TRUNK));
        assert_eq!(dial["caller_contact_host"], TRUNK);
        let mut ordinary = serde_json::json!({"targets": []});
        present_to_the_caller(&mut ordinary, None);
        assert!(ordinary.get("caller_contact_host").is_none());
    }

    /// **A Teams caller going out through a trunk is answered in SRTP**, because every carrier profile
    /// answers its caller plain RTP, which Teams refuses. The carrier half still follows the trunk.
    #[test]
    fn a_teams_caller_dialling_out_is_answered_in_srtp_whatever_the_carrier_takes() {
        use siphon_pbx_core::siphon_sip::{TEAMS_PROFILE, TEAMS_TO_TRUNK_PROFILE, TRUNK_PROFILE};
        assert_eq!(
            outbound_profile(CallerOrigin::Elsewhere, trunks::CarrierMedia::Plain, true),
            TEAMS_TO_TRUNK_PROFILE
        );
        assert_eq!(
            outbound_profile(CallerOrigin::Elsewhere, trunks::CarrierMedia::Srtp, true),
            TEAMS_PROFILE
        );
        // The control: the same call from a carrier is the plain trunk profile.
        assert_eq!(
            outbound_profile(CallerOrigin::Elsewhere, trunks::CarrierMedia::Plain, false),
            TRUNK_PROFILE
        );
        let arguments = outbound_arguments(
            &[carrier_leg(trunks::CarrierMedia::Plain)],
            CallerOrigin::Elsewhere,
            true,
            30_000,
            WhenAnswered::ConnectTheWaitingCaller,
        );
        assert_eq!(arguments["profile"], TEAMS_TO_TRUNK_PROFILE);
    }

    fn a_phone_on_another_node() -> RingTarget {
        RingTarget::Node(crate::control::NodeLeg::new(
            "sip:202@office.test:5061",
            "node-b",
            "198.51.100.3".parse().expect("address"),
            "198.51.100.2".parse().expect("address"),
            "v1;signed".to_owned(),
        ))
    }

    /// A caller that still relays to another party since an earlier bridge (the caller of a warm transfer,
    /// taken off its consult) cannot be the source of an early offer, which siphon-sip refuses
    /// (`caller_relaying`): the phone and the other node are offered late, on the same ringing bridge. The
    /// same targets on an ordinary bridging dial are the control: offered early.
    #[test]
    fn a_relaying_caller_offers_its_phones_late_where_an_anchored_one_offers_them_early() {
        let offers = |when_answered| {
            let arguments = ring_arguments(
                &[aor("sip:213@office.test"), a_phone_on_another_node()],
                20_000,
                &[],
                None,
                when_answered,
                CallerOrigin::Elsewhere,
                false,
            );
            assert_eq!(arguments["on_answer"], "bridge");
            assert_eq!(arguments["ringback"], true);
            arguments["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .map(|target| target.get("offer").cloned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            offers(WhenAnswered::BridgeOntoARelayingCaller),
            vec![None, None]
        );
        let early = Some(serde_json::json!("early"));
        assert_eq!(
            offers(WhenAnswered::BridgeOntoTheCallersAnchor),
            vec![early.clone(), early]
        );
    }

    /// A ring group with a phone here and a phone on another node is one parallel dial: the local phone as
    /// `{aor}`, the remote one as a `{uri}` to that node's siphon-sip carrying the hop, its own profile, this
    /// node's Contact host and the caller as presented, and a profile at the dial level, which a connecting
    /// dial whose targets mix naming a profile and naming none needs.
    #[test]
    fn a_ring_of_a_local_and_a_remote_phone_is_one_parallel_dial_naming_a_dial_profile() {
        let presented = PresentedCaller {
            uri: "sip:201@office.test".to_owned(),
            display: "Alex Morgan".to_owned(),
        };
        let arguments = ring_arguments(
            &[aor("sip:203@office.test"), a_phone_on_another_node()],
            20_000,
            &[("Diversion".to_owned(), "<sip:200@office.test>".to_owned())],
            Some(&presented),
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::RegisteredPhone,
            false,
        );
        assert_eq!(arguments["strategy"], "parallel");
        assert_eq!(
            arguments["profile"],
            serde_json::json!(siphon_pbx_core::siphon_sip::PHONE_PROFILE)
        );
        assert_eq!(arguments["targets"][0]["aor"], "sip:203@office.test");
        assert_eq!(
            arguments["targets"][1],
            serde_json::json!({
                "uri": "sip:202@office.test:5061;x-siphon-node=node-b",
                "to": "sip:202@office.test:5061",
                "next_hop": "sip:198.51.100.3:5060;transport=tcp",
                "headers": {
                    "Diversion": "<sip:200@office.test>",
                    "X-Siphon-Cluster": "v1;signed",
                },
                "profile": siphon_pbx_core::siphon_sip::PHONE_TO_TRUNK_TO_NODE_PROFILE,
                "contact_host": "198.51.100.2",
                "from": "sip:201@office.test",
                "from_display": "Alex Morgan",
            })
        );
    }

    /// Every dial holding a phone on another node names a profile at the dial level, whatever else it holds
    /// and however it reaches the caller; a bridging one offers the other node early.
    #[test]
    fn a_dial_holding_a_remote_phone_always_names_a_dial_profile() {
        for when in [
            WhenAnswered::ConnectTheWaitingCaller,
            WhenAnswered::BridgeOntoTheCallersAnchor,
            WhenAnswered::BridgeWithoutARingback,
        ] {
            let arguments = ring_arguments(
                &[a_phone_on_another_node()],
                20_000,
                &[],
                None,
                when,
                CallerOrigin::Elsewhere,
                false,
            );
            assert!(arguments["profile"].is_string(), "{when:?}: {arguments}");
            assert_eq!(
                arguments["targets"][0]["profile"],
                siphon_pbx_core::siphon_sip::TRUNK_TO_NODE_PROFILE
            );
            let early = arguments["targets"][0].get("offer").cloned();
            match when {
                WhenAnswered::ConnectTheWaitingCaller => assert_eq!(early, None),
                _ => assert_eq!(early, Some(serde_json::json!("early"))),
            }
        }
    }

    // ── A browser on one leg ────────────────────────────────────────────────────────────────────────

    fn ring(
        targets: &[RingTarget],
        when_answered: WhenAnswered,
        caller: CallerOrigin,
    ) -> serde_json::Value {
        ring_arguments(targets, 20_000, &[], None, when_answered, caller, false)
    }

    fn browser(text: &str) -> RingTarget {
        RingTarget::Browser(text.to_owned())
    }

    #[test]
    fn a_ring_that_reaches_only_browsers_is_dialled_with_the_profile_for_who_is_calling() {
        use siphon_pbx_core::siphon_sip::{
            BROWSER_TO_BROWSER_PROFILE, PHONE_TO_BROWSER_PROFILE, TO_BROWSER_PROFILE,
        };
        for (caller, expected) in [
            (CallerOrigin::Elsewhere, TO_BROWSER_PROFILE),
            (CallerOrigin::RegisteredPhone, PHONE_TO_BROWSER_PROFILE),
            (CallerOrigin::RegisteredBrowser, BROWSER_TO_BROWSER_PROFILE),
        ] {
            for when_answered in [
                WhenAnswered::ConnectTheWaitingCaller,
                WhenAnswered::BridgeOntoTheCallersAnchor,
            ] {
                let arguments = ring(&[browser("sip:201@office.test")], when_answered, caller);
                assert_eq!(
                    arguments["profile"], expected,
                    "{caller:?} {when_answered:?}"
                );
                assert_eq!(arguments["targets"][0]["aor"], "sip:201@office.test");
                assert!(
                    arguments["targets"][0].get("profile").is_none(),
                    "the dial's own profile is the browsers', so no target repeats it: {arguments}"
                );
            }
        }
    }

    #[test]
    fn a_browser_in_a_ring_with_a_phone_names_its_own_profile_and_the_phone_keeps_the_dials() {
        use siphon_pbx_core::siphon_sip::{PHONE_PROFILE, TO_BROWSER_PROFILE};
        let arguments = ring(
            &[aor("sip:202@office.test"), browser("sip:201@office.test")],
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
        );
        assert_eq!(arguments["profile"], PHONE_PROFILE);
        assert!(
            arguments["targets"][0].get("profile").is_none(),
            "{arguments}"
        );
        assert_eq!(arguments["targets"][1]["profile"], TO_BROWSER_PROFILE);
    }

    /// The ring a node serves for another node's hop is built from `RingTarget::registered_here` with the
    /// caller `Elsewhere`, the same function the node's own ring is built from. A browser's address is
    /// dialled under the browser form and a phone's under the phone profile (whose contacts siphon-sip
    /// resolves per transport, so a browser beside a desk phone is offered each its own).
    #[test]
    fn a_ring_served_for_a_hop_offers_a_browser_the_browser_form_and_a_phone_the_phones() {
        use siphon_pbx_core::siphon_sip::{PHONE_PROFILE, TO_BROWSER_PROFILE};
        let served = |browser_only| {
            ring(
                &[RingTarget::registered_here(
                    "sip:201@office.test".to_owned(),
                    browser_only,
                )],
                WhenAnswered::ConnectTheWaitingCaller,
                CallerOrigin::Elsewhere,
            )
        };
        assert_eq!(served(true)["profile"], TO_BROWSER_PROFILE);
        // The control: the same hop for an address that is not a browser's keeps the phone profile.
        assert_eq!(served(false)["profile"], PHONE_PROFILE);
        // And it is what the node's own ring of the same address is dialled with.
        let own = ring(
            &[browser("sip:201@office.test")],
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::Elsewhere,
        );
        assert_eq!(served(true), own);
    }

    #[test]
    fn a_browser_calling_a_phone_rings_it_under_the_browser_to_phone_profile() {
        use siphon_pbx_core::siphon_sip::{BROWSER_TO_PHONE_PROFILE, PHONE_PROFILE};
        let arguments = ring(
            &[aor("sip:202@office.test")],
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::RegisteredBrowser,
        );
        assert_eq!(arguments["profile"], BROWSER_TO_PHONE_PROFILE);
        // The positive control: the same ring for one of our desk phones is the phone profile, so the
        // browser's profile is chosen by the caller and not by every ring.
        let from_phone = ring(
            &[aor("sip:202@office.test")],
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::RegisteredPhone,
        );
        assert_eq!(from_phone["profile"], PHONE_PROFILE);
    }

    #[test]
    fn a_browser_is_rung_exactly_as_a_phone_is() {
        // Only the media differs: the target, its identity and its early offer are one rule for both.
        let presented = PresentedCaller {
            uri: "sip:+15550142@office.test".to_owned(),
            display: "Test Caller".to_owned(),
        };
        for when_answered in [
            WhenAnswered::ConnectTheWaitingCaller,
            WhenAnswered::BridgeOntoTheCallersAnchor,
        ] {
            assert_eq!(
                phone_target("sip:201@office.test", Some(&presented), when_answered),
                ring_arguments(
                    &[browser("sip:201@office.test")],
                    20_000,
                    &[],
                    Some(&presented),
                    when_answered,
                    CallerOrigin::Elsewhere,
                    false,
                )["targets"][0],
                "{when_answered:?}"
            );
        }
        assert_eq!(browser("sip:201@office.test").key(), "sip:201@office.test");
        assert_eq!(
            browser("sip:201@office.test").keys(),
            vec!["sip:201@office.test"]
        );
    }

    #[test]
    fn a_browser_caller_is_anchored_answered_and_handed_to_a_bot_as_a_browser() {
        use siphon_pbx_core::siphon_sip::{
            BROWSER_VOICE_BOT_BOT_TURNS_PROFILE, BROWSER_VOICE_BOT_PROFILE,
            BROWSER_VOICE_BOT_RAW_PROFILE,
        };
        assert_eq!(
            anchor_profile(CallerOrigin::RegisteredBrowser),
            BROWSER_ANCHOR_PROFILE
        );
        for (media, expected) in [
            (BotMedia::EngineTurns, BROWSER_VOICE_BOT_PROFILE),
            (BotMedia::BotTurns, BROWSER_VOICE_BOT_BOT_TURNS_PROFILE),
            (BotMedia::Raw, BROWSER_VOICE_BOT_RAW_PROFILE),
        ] {
            assert_eq!(
                bot_profile(CallerOrigin::RegisteredBrowser, media),
                expected
            );
            // The positive control: the other two origins still get the plain pair.
            assert_ne!(bot_profile(CallerOrigin::RegisteredPhone, media), expected);
            assert_ne!(bot_profile(CallerOrigin::Elsewhere, media), expected);
        }
        // A bot hand-over's arguments name the profile the answer path does.
        assert_eq!(
            bot_bridge_arguments(
                CallerOrigin::RegisteredBrowser,
                BotMedia::EngineTurns,
                "wss://bot.example.test/stream"
            )["profile"],
            BROWSER_VOICE_BOT_PROFILE
        );
    }

    #[test]
    fn a_browser_calling_out_takes_the_browser_profile_for_the_trunks_media() {
        use siphon_pbx_core::siphon_sip::{
            BROWSER_TO_TRUNK_PROFILE, BROWSER_TO_TRUNK_SRTP_PROFILE,
        };
        assert_eq!(
            outbound_profile(
                CallerOrigin::RegisteredBrowser,
                trunks::CarrierMedia::Plain,
                false
            ),
            BROWSER_TO_TRUNK_PROFILE
        );
        assert_eq!(
            outbound_profile(
                CallerOrigin::RegisteredBrowser,
                trunks::CarrierMedia::Srtp,
                false
            ),
            BROWSER_TO_TRUNK_SRTP_PROFILE
        );
        assert_eq!(
            teams_profile(CallerOrigin::RegisteredBrowser),
            siphon_pbx_core::siphon_sip::BROWSER_TO_TEAMS_PROFILE
        );
    }

    /// A web call is a browser leg without a registration: every choice of media profile it makes is the
    /// registered browser's, so the same profile is on the wire. The phone and the carrier are the controls
    /// that the choice is by who is calling and not the same for everyone.
    #[test]
    fn a_web_call_takes_every_media_profile_a_registered_browser_does() {
        use siphon_pbx_core::siphon_sip::BROWSER_TO_PHONE_PROFILE;
        let (web, browser) = (CallerOrigin::WebCall, CallerOrigin::RegisteredBrowser);
        assert_eq!(anchor_profile(web), anchor_profile(browser));
        assert_eq!(anchor_profile(web), BROWSER_ANCHOR_PROFILE);
        assert_ne!(anchor_profile(CallerOrigin::Elsewhere), anchor_profile(web));
        for media in BotMedia::ALL {
            assert_eq!(bot_profile(web, media), bot_profile(browser, media));
            assert_ne!(
                bot_profile(CallerOrigin::RegisteredPhone, media),
                bot_profile(web, media)
            );
            assert_eq!(
                bot_bridge_arguments(web, media, "wss://bot.example.test/stream")["profile"],
                bot_bridge_arguments(browser, media, "wss://bot.example.test/stream")["profile"]
            );
        }
        for carrier in [trunks::CarrierMedia::Plain, trunks::CarrierMedia::Srtp] {
            assert_eq!(
                outbound_profile(web, carrier, false),
                outbound_profile(browser, carrier, false)
            );
            assert_ne!(
                outbound_profile(CallerOrigin::Elsewhere, carrier, false),
                outbound_profile(web, carrier, false)
            );
        }
        assert_eq!(teams_profile(web), teams_profile(browser));
        assert_eq!(browser_callee_profile(web), browser_callee_profile(browser));
        let ring_from = |caller| {
            ring(
                &[aor("sip:202@office.test")],
                WhenAnswered::ConnectTheWaitingCaller,
                caller,
            )["profile"]
                .clone()
        };
        assert_eq!(ring_from(web), BROWSER_TO_PHONE_PROFILE);
        assert_eq!(ring_from(web), ring_from(browser));
    }

    #[test]
    fn every_profile_a_browser_origin_can_name_is_one_siphon_sip_is_started_with() {
        // The renderer writes the profiles and this file names them; a name only one side knows fails
        // every such call on the wire ("siphon-sip refuses a profile it was not started with"). Walked
        // from the choosing functions, not from a list written beside them.
        let rendered: std::collections::BTreeSet<&str> =
            siphon_pbx_core::siphon_sip::rendered_profile_names(true, true, true)
                .into_iter()
                .collect();
        let mut named = vec![anchor_profile(CallerOrigin::RegisteredBrowser)];
        for media in BotMedia::ALL {
            named.push(bot_profile(CallerOrigin::RegisteredBrowser, media));
        }
        for carrier in [trunks::CarrierMedia::Plain, trunks::CarrierMedia::Srtp] {
            named.push(outbound_profile(
                CallerOrigin::RegisteredBrowser,
                carrier,
                false,
            ));
        }
        named.push(teams_profile(CallerOrigin::RegisteredBrowser));
        for caller in [
            CallerOrigin::Elsewhere,
            CallerOrigin::RegisteredPhone,
            CallerOrigin::RegisteredBrowser,
            CallerOrigin::WebCall,
        ] {
            named.push(browser_callee_profile(caller));
            named.extend(ring_profile(
                &[aor("sip:201@office.test")],
                WhenAnswered::ConnectTheWaitingCaller,
                caller,
            ));
            named.extend(ring_profile(
                &[browser("sip:201@office.test")],
                WhenAnswered::BridgeOntoTheCallersAnchor,
                caller,
            ));
        }
        for name in named {
            assert!(
                rendered.contains(name),
                "{name} is named here and not rendered"
            );
        }
    }

    /// A WhatsApp caller's every path through the live adapter names a WhatsApp profile, each of which is
    /// asserted by name here (not derived from the function under test) and is one siphon-sip is started
    /// with.
    #[test]
    fn a_whatsapp_caller_is_answered_rung_transferred_and_dialled_out_under_profiles_of_its_own() {
        use siphon_pbx_core::siphon_sip::{
            WHATSAPP_PROFILE, WHATSAPP_TO_BROWSER_PROFILE, WHATSAPP_TO_PHONE_PROFILE,
            WHATSAPP_TO_TEAMS_PROFILE, WHATSAPP_TO_TRUNK_PROFILE,
            WHATSAPP_VOICE_BOT_BOT_TURNS_PROFILE, WHATSAPP_VOICE_BOT_PROFILE,
            WHATSAPP_VOICE_BOT_RAW_PROFILE,
        };
        let whatsapp = CallerOrigin::WhatsApp;
        // An anchored answer: a prompt, a menu, voicemail, a queue's wait.
        assert_eq!(anchor_profile(whatsapp), WHATSAPP_PROFILE);
        // A voice bot, by its own media setting, on the answer and on the attach.
        for (media, expected) in [
            (BotMedia::EngineTurns, WHATSAPP_VOICE_BOT_PROFILE),
            (BotMedia::BotTurns, WHATSAPP_VOICE_BOT_BOT_TURNS_PROFILE),
            (BotMedia::Raw, WHATSAPP_VOICE_BOT_RAW_PROFILE),
        ] {
            assert_eq!(bot_profile(whatsapp, media), expected, "{media:?}");
            assert_eq!(
                bot_bridge_arguments(whatsapp, media, "wss://bot.example.test/stream")["profile"],
                expected,
                "{media:?}"
            );
        }
        // A ring: an extension, a group, a queue's offer all dial phones registered here.
        let ring_from = |targets: &[RingTarget], when| ring_profile(targets, when, whatsapp);
        for when in [
            WhenAnswered::ConnectTheWaitingCaller,
            WhenAnswered::BridgeOntoTheCallersAnchor,
        ] {
            assert_eq!(
                ring_from(&[aor("sip:201@office.test")], when),
                Some(WHATSAPP_TO_PHONE_PROFILE)
            );
            assert_eq!(
                ring_from(&[browser("sip:201@office.test")], when),
                Some(WHATSAPP_TO_BROWSER_PROFILE)
            );
            assert_eq!(
                ring_from(&[teams_user("+15550101")], when),
                Some(WHATSAPP_TO_TEAMS_PROFILE)
            );
        }
        // A phone and a browser at once: the dial's own profile is the phone's, the browser names its own.
        let mixed = ring(
            &[aor("sip:201@office.test"), browser("sip:202@office.test")],
            WhenAnswered::BridgeOntoTheCallersAnchor,
            whatsapp,
        );
        assert_eq!(mixed["profile"], WHATSAPP_TO_PHONE_PROFILE);
        assert_eq!(mixed["targets"][1]["profile"], WHATSAPP_TO_BROWSER_PROFILE);
        // A transfer to a phone, and a call out (or a forward) through a carrier, by what the carrier takes.
        assert_eq!(
            transfer_to_phone_profile(whatsapp, false),
            WHATSAPP_TO_PHONE_PROFILE
        );
        // Handed to a browser, the same WhatsApp caller is answered as Meta takes it on its half and the
        // browser gets its own, as a ring to a browser gives it.
        assert_eq!(
            transfer_to_phone_profile(whatsapp, true),
            WHATSAPP_TO_BROWSER_PROFILE
        );
        assert_eq!(
            outbound_profile(whatsapp, trunks::CarrierMedia::Plain, false),
            WHATSAPP_TO_TRUNK_PROFILE
        );
        // The positive control: the same sites for anybody else do not name one of these.
        for other in [
            CallerOrigin::Elsewhere,
            CallerOrigin::RegisteredPhone,
            CallerOrigin::RegisteredBrowser,
        ] {
            for name in [
                anchor_profile(other),
                bot_profile(other, BotMedia::EngineTurns),
                transfer_to_phone_profile(other, false),
                transfer_to_phone_profile(other, true),
                outbound_profile(other, trunks::CarrierMedia::Plain, false),
                teams_profile(other),
                browser_callee_profile(other),
            ] {
                assert!(!name.starts_with("whatsapp"), "{other:?} named {name}");
            }
        }
    }

    /// A transfer to an extension registered only from browsers is dialled what a browser answers
    /// (DTLS-SRTP and ICE), by who stays on the call, exactly as a ring to that browser is. The positive
    /// control is the same survivor handed to a phone, which keeps the phone's profile (and a WhatsApp
    /// survivor its own variant), so the browser form is what `browser_only` decides and nothing else.
    #[test]
    fn a_transfer_to_a_browser_only_extension_is_dialled_the_browser_profile_and_a_phone_keeps_its_own()
     {
        use siphon_pbx_core::siphon_sip::{
            BROWSER_TO_BROWSER_PROFILE, PHONE_PROFILE, PHONE_TO_BROWSER_PROFILE,
            TO_BROWSER_PROFILE, WHATSAPP_TO_BROWSER_PROFILE, WHATSAPP_TO_PHONE_PROFILE,
        };
        for (survivor, to_browser, to_phone) in [
            (CallerOrigin::Elsewhere, TO_BROWSER_PROFILE, PHONE_PROFILE),
            (
                CallerOrigin::RegisteredPhone,
                PHONE_TO_BROWSER_PROFILE,
                PHONE_PROFILE,
            ),
            (
                CallerOrigin::RegisteredBrowser,
                BROWSER_TO_BROWSER_PROFILE,
                PHONE_PROFILE,
            ),
            (
                CallerOrigin::WhatsApp,
                WHATSAPP_TO_BROWSER_PROFILE,
                WHATSAPP_TO_PHONE_PROFILE,
            ),
        ] {
            assert_eq!(
                transfer_to_phone_profile(survivor, true),
                to_browser,
                "{survivor:?} handed to a browser"
            );
            assert_eq!(
                transfer_to_phone_profile(survivor, false),
                to_phone,
                "{survivor:?} handed to a phone"
            );
            assert_eq!(
                transfer_to_phone_profile(survivor, true),
                browser_callee_profile(survivor),
                "a transfer and a ring offer a browser the same media"
            );
        }
    }

    /// A transfer to a phone on another node is dialled as a ring reaches it: the same hop header, next hop
    /// and Contact host a [`node_target`] carries, and the party handed over as the identity shown. The
    /// positive control is a transfer to a phone on this node, which carries none of them, since siphon-sip
    /// refuses a `next_hop` beside an `{aor}` target.
    #[test]
    fn a_transfer_to_a_phone_on_another_node_carries_the_hop_the_ring_carries_and_a_local_one_none()
    {
        let leg = NodeLeg::new(
            "sip:202@office.test:5061",
            "node-b",
            "198.51.100.2".parse().expect("address"),
            "198.51.100.1".parse().expect("address"),
            "v1;signed".to_owned(),
        );
        let shown = PresentedCaller::at("+15550100", "Alice", "office.test");
        let dial = transfer_dial_to_a_node(&leg, shown.as_ref());
        let ring = node_target(
            &leg,
            &[],
            shown.as_ref(),
            WhenAnswered::ConnectTheWaitingCaller,
            CallerOrigin::RegisteredPhone,
            false,
        );
        assert_eq!(dial.next_hop.as_deref(), ring["next_hop"].as_str());
        assert_eq!(dial.contact_host.as_deref(), ring["contact_host"].as_str());
        assert_eq!(dial.from.as_deref(), ring["from"].as_str());
        assert_eq!(dial.from_display.as_deref(), ring["from_display"].as_str());
        assert_eq!(
            dial.headers,
            vec![(
                siphon_pbx_core::cluster_hop::HEADER.to_owned(),
                "v1;signed".to_owned()
            )]
        );
        assert_eq!(
            ring["headers"][siphon_pbx_core::cluster_hop::HEADER],
            "v1;signed"
        );
        assert_eq!(
            ring["uri"], leg.uri,
            "the transfer dials the ring's Request-URI"
        );
        // The positive control: a phone on this node takes neither a next hop nor a hop header.
        let local = transfer_dial_to_a_phone(shown.as_ref());
        assert!(
            local.next_hop.is_none() && local.headers.is_empty() && local.contact_host.is_none()
        );
    }

    #[test]
    fn the_adapter_refuses_to_dial_a_carrier_for_a_whatsapp_caller_and_not_for_anyone_else() {
        let leg = OutboundLeg {
            credentials: None,
            uri: "sip:+15550100@carrier.test".to_owned(),
            from: None,
            p_asserted_identity: None,
            headers: Vec::new(),
            carrier_media: trunks::CarrierMedia::Plain,
            next_hop: "sip:carrier.test:5060".to_owned(),
            relay: None,
            whatsapp: false,
        };
        let legs = [leg];
        assert!(matches!(
            refuse_a_breakout(CallerOrigin::WhatsApp, &legs),
            Err(VerbError::Refused { ref code, .. }) if code == "whatsapp_no_breakout"
        ));
        // The positive control: every other origin is let through to the carrier.
        for other in [
            CallerOrigin::Elsewhere,
            CallerOrigin::RegisteredPhone,
            CallerOrigin::RegisteredBrowser,
            CallerOrigin::WebCall,
        ] {
            assert!(refuse_a_breakout(other, &legs).is_ok(), "{other:?}");
        }
    }

    #[test]
    fn a_whatsapp_caller_is_neither_a_registered_client_nor_a_browser() {
        assert!(CallerOrigin::WhatsApp.is_whatsapp());
        assert!(!CallerOrigin::WhatsApp.is_registered());
        assert!(!CallerOrigin::WhatsApp.is_browser());
        for other in [
            CallerOrigin::Elsewhere,
            CallerOrigin::RegisteredPhone,
            CallerOrigin::RegisteredBrowser,
            CallerOrigin::WebCall,
        ] {
            assert!(!other.is_whatsapp(), "{other:?}");
        }
    }

    #[test]
    fn every_profile_a_whatsapp_origin_can_name_is_one_siphon_sip_is_started_with() {
        // Walked from the choosing functions, as the browser's walk is. A WhatsApp caller and a Teams SBC
        // are both on, the only deployment where every one of them is reachable.
        let rendered: std::collections::BTreeSet<&str> =
            siphon_pbx_core::siphon_sip::rendered_profile_names(true, true, true)
                .into_iter()
                .collect();
        let whatsapp = CallerOrigin::WhatsApp;
        let mut named = vec![
            anchor_profile(whatsapp),
            transfer_to_phone_profile(whatsapp, false),
            transfer_to_phone_profile(whatsapp, true),
            teams_profile(whatsapp),
            browser_callee_profile(whatsapp),
        ];
        for media in BotMedia::ALL {
            named.push(bot_profile(whatsapp, media));
        }
        // The hop to a phone on another node, the one place a WhatsApp caller meets this function.
        named.push(outbound_profile(
            whatsapp,
            trunks::CarrierMedia::Plain,
            false,
        ));
        for when in [
            WhenAnswered::ConnectTheWaitingCaller,
            WhenAnswered::BridgeOntoTheCallersAnchor,
        ] {
            for targets in [
                vec![aor("sip:201@office.test")],
                vec![browser("sip:201@office.test")],
                vec![teams_user("+15550101")],
            ] {
                named.extend(ring_profile(&targets, when, whatsapp));
            }
        }
        for name in named {
            assert!(
                rendered.contains(name),
                "{name} is named here and not rendered"
            );
        }
        // And a deployment without WhatsApp renders none of what this origin names: a WhatsApp caller can
        // only exist where it is on.
        let without: std::collections::BTreeSet<&str> =
            siphon_pbx_core::siphon_sip::rendered_profile_names(true, false, true)
                .into_iter()
                .collect();
        assert!(!without.contains(siphon_pbx_core::siphon_sip::WHATSAPP_PROFILE));
    }

    /// The leg that faces another node is named the twin that flags it `asymmetric`, for every caller, and
    /// the twin is the original's own name with the hop suffix: `TO_NODE_TWINS` is the one table both sides
    /// read, so the chooser cannot name a profile the renderer does not write.
    #[test]
    fn a_leg_dialled_to_another_node_names_the_twin_of_the_profile_it_would_have_had() {
        use siphon_pbx_core::siphon_sip::TO_NODE_TWINS;
        for caller in [
            CallerOrigin::RegisteredPhone,
            CallerOrigin::RegisteredBrowser,
            CallerOrigin::WebCall,
            CallerOrigin::WhatsApp,
            CallerOrigin::Elsewhere,
            CallerOrigin::ClusterNode,
        ] {
            for teams_caller in [false, true] {
                // A Teams caller is never a WhatsApp one, and a WhatsApp caller is never a Teams one.
                if teams_caller && caller == CallerOrigin::WhatsApp {
                    continue;
                }
                // Another node's call placed on from here is dialled to a node as a carrier's would be.
                let basis = if caller == CallerOrigin::ClusterNode {
                    CallerOrigin::Elsewhere
                } else {
                    caller
                };
                let original = outbound_profile(basis, trunks::CarrierMedia::Plain, teams_caller);
                let twin = node_profile(caller, teams_caller);
                assert!(
                    TO_NODE_TWINS.contains(&(original, twin)),
                    "{caller:?} (teams {teams_caller}) is dialled to a node with {twin}, which is not \
                     the twin of {original}"
                );
            }
        }
    }

    /// The call another node placed is dialled on with the profile that flags its leg, whichever way it is
    /// rung or placed out, and a call from anywhere else keeps the profile it always had (the positive
    /// control: without it the test would pass if every caller were treated as a node).
    #[test]
    fn a_call_another_node_placed_is_dialled_on_with_the_profile_that_flags_its_leg() {
        use siphon_pbx_core::siphon_sip::{
            FROM_NODE_TWINS, PHONE_FROM_NODE_PROFILE, PHONE_PROFILE, TO_BROWSER_FROM_NODE_PROFILE,
            TO_BROWSER_PROFILE, TRUNK_FROM_NODE_PROFILE, TRUNK_PROFILE,
            TRUNK_SRTP_FROM_NODE_PROFILE, TRUNK_SRTP_PROFILE,
        };
        let ring_of = |targets: &[RingTarget], caller| {
            ring_arguments(
                targets,
                20_000,
                &[],
                None,
                WhenAnswered::ConnectTheWaitingCaller,
                caller,
                false,
            )
        };
        let phone = [aor("sip:202@office.test")];
        assert_eq!(
            ring_of(&phone, CallerOrigin::ClusterNode)["profile"],
            PHONE_FROM_NODE_PROFILE
        );
        assert_eq!(
            ring_of(&phone, CallerOrigin::Elsewhere)["profile"],
            PHONE_PROFILE,
            "a carrier's call to the same phone is not a hop"
        );
        let browser_only = [browser("sip:202@office.test")];
        assert_eq!(
            ring_of(&browser_only, CallerOrigin::ClusterNode)["profile"],
            TO_BROWSER_FROM_NODE_PROFILE
        );
        assert_eq!(
            ring_of(&browser_only, CallerOrigin::Elsewhere)["profile"],
            TO_BROWSER_PROFILE
        );
        let mixed = ring_of(
            &[aor("sip:201@office.test"), browser("sip:202@office.test")],
            CallerOrigin::ClusterNode,
        );
        assert_eq!(mixed["profile"], PHONE_FROM_NODE_PROFILE);
        assert_eq!(mixed["targets"][1]["profile"], TO_BROWSER_FROM_NODE_PROFILE);
        for (carrier, hop, plain) in [
            (
                trunks::CarrierMedia::Plain,
                TRUNK_FROM_NODE_PROFILE,
                TRUNK_PROFILE,
            ),
            (
                trunks::CarrierMedia::Srtp,
                TRUNK_SRTP_FROM_NODE_PROFILE,
                TRUNK_SRTP_PROFILE,
            ),
        ] {
            assert_eq!(
                outbound_profile(CallerOrigin::ClusterNode, carrier, false),
                hop
            );
            assert_eq!(
                outbound_profile(CallerOrigin::Elsewhere, carrier, false),
                plain
            );
        }
        // Each is a pair the renderer writes, by the one table.
        for (original, twin) in [
            (PHONE_PROFILE, PHONE_FROM_NODE_PROFILE),
            (TO_BROWSER_PROFILE, TO_BROWSER_FROM_NODE_PROFILE),
            (TRUNK_PROFILE, TRUNK_FROM_NODE_PROFILE),
            (TRUNK_SRTP_PROFILE, TRUNK_SRTP_FROM_NODE_PROFILE),
        ] {
            assert!(FROM_NODE_TWINS.contains(&(original, twin)));
        }
    }
}
