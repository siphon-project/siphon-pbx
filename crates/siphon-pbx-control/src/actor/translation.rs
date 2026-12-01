//! A call's translation, as the call's own actor carries it out.
//!
//! The Translate step opens a session that names the call to the organisation's translator and records the
//! intent; the split itself starts at the bridge (`media_session_replaced`), and the engine's start and end
//! of it, the callee who answered and the seconds the call was translated are kept here. What is attached to the
//! call's audio, and re-attached after every bridge, is [`crate::media_intent::Translation`].

use super::*;
use crate::translation::Opening;
use siphon_pbx_core::live_call_registry::{
    Side, TranslationLanguages, TranslationRefusal, TranslationReply, TranslationState,
};

/// A call's translation as the call's actor keeps it.
pub(super) struct TranslationCall {
    tenant: TenantId,
    /// The session's token, which every write to the brief is made with.
    token: String,
    /// How the callee's language is settled once somebody answers.
    callee_language: siphon_pbx_flow::model::CalleeLanguage,
    /// When the stretch now running began, on the injected clock. `None` while no split is on the call.
    stretch_started: Option<jiff::Timestamp>,
    /// Whole seconds of every stretch that has finished.
    secs: i64,
    /// How many of this call's translated seconds have been counted on the metrics, so each is counted once
    /// however many times a stretch closes. See [`Calling::meter_the_translation`].
    metered_secs: i64,
    /// Why the last stretch ended, as the engine said it, or this PBX's own word where it said none.
    end_reason: Option<String>,
    /// The SIP Call-ID of the party the caller is connected to now, from siphon-sip's own events: the dial's
    /// answered branch, and after a transfer the leg that took the transferor's place.
    connected_leg: Option<String>,
    /// The split running now, as the engine named it. `None` while none is.
    current_stream: Option<String>,
    /// The split most recently closed here. An end for it that arrives later is the engine catching up, and
    /// must not touch whatever replaced it.
    last_closed_stream: Option<String>,
    /// The split a switch-off took down, until the engine's own end for it arrives (or a new split, or a
    /// transfer, makes it irrelevant). What the console reads as "ending".
    awaiting_end: Option<String>,
}

impl Calling<'_> {
    /// Arrange for this call to be translated once it connects.
    ///
    /// **The step is the consent and the only consent**, as a Transcribe step is: nothing reaches a
    /// translator unless a flow the call ran through has a Translate step in it. What it does here is open
    /// the session that names the call and the caller to the organisation's translator and record the intent;
    /// the split itself starts at the bridge (`media_session_replaced`), because the engine refuses one on a
    /// call that is not answered and bridged to a second party.
    ///
    /// Every failure takes the block's `failed` port rather than ending the call: an organisation with no
    /// translator is the ordinary case, and the call then connects directly. The reason goes in the trace.
    pub(super) async fn start_translation(
        &mut self,
        caller_language: siphon_pbx_flow::ids::LanguageTag,
        callee_language: siphon_pbx_flow::model::CalleeLanguage,
        executor: &mut CallExecutor,
        services: &Services,
        directory: &StaticDirectory,
        tenant: &TenantId,
    ) -> Step {
        if self.translation.is_some() {
            // A second step on the same call changes nothing: the session is the call's, and a second one
            // would hand the translator two briefs for one conversation.
            tracing::info!(
                sip_call_id = self.sip_call_id,
                "the call is already set to be translated; a second Translate step changes nothing"
            );
            return Step::Restart(executor.handle(
                services.clock.now(),
                Event::TranslationStarted,
                directory,
            ));
        }
        let caller = siphon_pbx_core::translation_sessions::Party {
            role: siphon_pbx_core::translation_sessions::Role::Caller,
            name: Some(self.caller_name.clone()).filter(|name| !name.is_empty()),
            number: Some(self.caller_number.clone()).filter(|number| !number.is_empty()),
            language: caller_language.to_string(),
            sip_call_id: Some(self.sip_call_id.to_owned()),
        };
        let opened = match services
            .translation
            .open(tenant, self.sip_call_id, &caller, self.slot_owner(services))
            .await
        {
            Ok(Opening::Opened(opened)) => opened,
            Ok(Opening::NoTranslator) => {
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    "the organisation has no translator, so the call is not translated and the step \
                     takes its failed port"
                );
                return self.not_translated(
                    "no translator is configured for the organisation",
                    executor,
                    services,
                    directory,
                );
            }
            Ok(Opening::LimitReached(reached)) => {
                tracing::warn!(
                    sip_call_id = self.sip_call_id,
                    organisation = %tenant,
                    scope = ?reached.scope,
                    limit = reached.limit,
                    "{reached}, so the call is not translated: the step takes its failed port and the \
                     call connects directly"
                );
                return self.not_translated(
                    &format!("translation is not available: {reached}"),
                    executor,
                    services,
                    directory,
                );
            }
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    %error,
                    "a translation session could not be opened"
                );
                return self.not_translated(
                    &format!("a translation session could not be opened: {error}"),
                    executor,
                    services,
                    directory,
                );
            }
        };
        self.media.translation = Some(media_intent::Translation::new(
            opened.ws_uri,
            opened.sample_rate,
        ));
        self.translation = Some(TranslationCall {
            tenant: tenant.clone(),
            token: opened.token,
            callee_language,
            stretch_started: None,
            secs: 0,
            metered_secs: 0,
            end_reason: None,
            connected_leg: None,
            current_stream: None,
            last_closed_stream: None,
            awaiting_end: None,
        });
        tracing::info!(
            sip_call_id = self.sip_call_id,
            "the call will be translated once its second party is connected"
        );
        Step::Restart(executor.handle(services.clock.now(), Event::TranslationStarted, directory))
    }

    /// Take the Translate block's `failed` port, with `reason` for the trace and the call log.
    fn not_translated(
        &self,
        reason: &str,
        executor: &mut CallExecutor,
        services: &Services,
        directory: &StaticDirectory,
    ) -> Step {
        Step::Restart(executor.handle(
            services.clock.now(),
            Event::TranslationUnavailable {
                reason: reason.to_owned(),
            },
            directory,
        ))
    }

    /// Tell the translator's session who answered, now the bridge has formed and the answering extension is
    /// known, and clear the channel mapping so a brief read next waits for the one the new split brings.
    ///
    /// The callee's language is settled here rather than when the step ran, because which user answers is
    /// known only now: a ring group's answerer is whoever picked up, and a transfer changes it.
    pub(super) async fn prepare_the_translation(&mut self, services: &Services) {
        // Who the caller is connected to, for the brief's channel mapping: the dial's answered branch, unless a
        // transfer has already named the party that replaced it.
        let answered_leg = self.legs.answered_sip_call_id().map(str::to_owned);
        let Some(translation) = &mut self.translation else {
            return;
        };
        if translation.connected_leg.is_none() {
            translation.connected_leg = answered_leg;
        }
        let translation = &*translation;
        let number = self
            .transferred_to
            .clone()
            .or_else(|| self.legs.answered_extension().map(str::to_owned));
        let holder = match &number {
            Some(number) => match services
                .translation
                .holder_of(&translation.tenant, number)
                .await
            {
                Ok(holder) => holder,
                Err(error) => {
                    tracing::error!(
                        sip_call_id = self.sip_call_id,
                        %error,
                        "the user who answered could not be looked up, so the translation uses the language \
                         the step names for a user with none"
                    );
                    None
                }
            },
            None => None,
        };
        let language = match &translation.callee_language {
            siphon_pbx_flow::model::CalleeLanguage::Fixed { language } => language.to_string(),
            siphon_pbx_flow::model::CalleeLanguage::AnsweringUser { fallback } => holder
                .as_ref()
                .and_then(|holder| holder.language.clone())
                .unwrap_or_else(|| fallback.to_string()),
        };
        let callee = siphon_pbx_core::translation_sessions::Party {
            role: siphon_pbx_core::translation_sessions::Role::Callee,
            name: holder.map(|holder| holder.name),
            number,
            language,
            sip_call_id: None,
        };
        if let Err(error) = services
            .translation
            .callee_joined(&translation.token, &callee)
            .await
        {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                %error,
                "the translation session could not be told who answered; the translator's brief will not \
                 name the callee"
            );
        }
        if let Err(error) = services
            .translation
            .channels(&translation.token, None)
            .await
        {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                %error,
                "the translation session's channel mapping could not be cleared; a brief read now may \
                 name the previous pairing"
            );
        }
    }

    /// The engine has split the call. Record which party is on which channel and when the stretch began.
    pub(super) async fn translation_started(
        &mut self,
        stream_id: &str,
        channels: &[siphon_control_client::proto::sip::WsSplitChannel],
        services: &Services,
    ) {
        let Some(translation) = &mut self.translation else {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                stream_id,
                "the engine split a call that has no translation; ignoring it"
            );
            return;
        };
        if self.media.translation.is_none() {
            // Switched off before the engine's start arrived: the split it announces was detached already,
            // and counting it would put seconds on a call that was no longer translated.
            tracing::info!(
                sip_call_id = self.sip_call_id,
                stream_id,
                "the engine announced a split that was switched off meanwhile; ignoring it"
            );
            return;
        }
        translation.awaiting_end = None;
        translation.stretch_started = Some(services.clock.now());
        translation.end_reason = None;
        translation.current_stream = Some(stream_id.to_owned());
        let own = self.sip_call_id;
        let mut mapping: Vec<siphon_pbx_core::translation_sessions::Channel> = channels
            .iter()
            .map(|entry| siphon_pbx_core::translation_sessions::Channel {
                channel: entry.channel,
                party: entry.party.clone(),
                role: entry.sip_call_id.as_deref().map(|id| {
                    if id == own {
                        siphon_pbx_core::translation_sessions::Role::Caller
                    } else {
                        siphon_pbx_core::translation_sessions::Role::Callee
                    }
                }),
                sip_call_id: entry.sip_call_id.clone(),
            })
            .collect();
        // The party the engine holds no dialog for is the other side of the one that is the call's own.
        let known = mapping
            .iter()
            .filter_map(|entry| entry.role)
            .collect::<Vec<_>>();
        if let [only] = known.as_slice() {
            let other = match only {
                siphon_pbx_core::translation_sessions::Role::Caller => {
                    siphon_pbx_core::translation_sessions::Role::Callee
                }
                siphon_pbx_core::translation_sessions::Role::Callee => {
                    siphon_pbx_core::translation_sessions::Role::Caller
                }
            };
            for entry in mapping.iter_mut().filter(|entry| entry.role.is_none()) {
                entry.role = Some(other);
            }
        }
        // siphon-sip leaves the answerer's Call-ID null for a dial that connects a caller nothing had answered
        // (`split_channels` in src/rtpengine/session.rs, v1.21.0: it fills it only for a bridged pair), but it
        // told this PBX who answered in its own events, `DialAnswered` and, after a transfer, `PeerReplaced`.
        // Only a gap is filled and only on a two-party split whose other side is the call's own dialog; a
        // value siphon-sip gave always wins, and nothing is invented where neither event said.
        if let Some(entry) = mapping.iter_mut().find(|entry| {
            entry.sip_call_id.is_none()
                && entry.role == Some(siphon_pbx_core::translation_sessions::Role::Callee)
        }) {
            match &translation.connected_leg {
                Some(leg) => entry.sip_call_id = Some(leg.clone()),
                None => tracing::warn!(
                    sip_call_id = self.sip_call_id,
                    stream_id,
                    "the engine named no Call-ID for the party the caller is connected to and no event said \
                     who it is, so the translator's brief leaves it out"
                ),
            }
        }
        if mapping.iter().any(|entry| entry.role.is_none()) {
            tracing::warn!(
                sip_call_id = self.sip_call_id,
                stream_id,
                "the engine named no party as this call's own, so the translator's brief says which \
                 channel is whose only as the engine does"
            );
        }
        tracing::info!(
            sip_call_id = self.sip_call_id,
            stream_id,
            channels = mapping.len(),
            "the media engine split the call: both parties now speak to and hear only the translator"
        );
        if let Err(error) = services
            .translation
            .channels(&translation.token, Some(&mapping))
            .await
        {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                %error,
                "the translation session could not be told which party is on which channel; the \
                 translator's brief will not carry the mapping"
            );
        }
    }

    /// The split ended: record it, and **never leave the call silent**.
    ///
    /// `isolated` is the engine's own word that the parties are still cut off from each other and hear
    /// nothing, which is true after every end but `detached` and `call_deleted`. Then the split is stopped
    /// at once, which is the only thing that lifts the isolation, and the call carries on direct. If the
    /// stop itself cannot be sent the line would stay open and silent, so the call is ended with a cause
    /// (`Some(event)` for the flow, which ends it); a call that is already gone needs nothing.
    pub(super) async fn translation_ended(
        &mut self,
        stream_id: &str,
        reason: &str,
        isolated: bool,
        services: &Services,
    ) -> Option<Event> {
        let now = services.clock.now();
        if let Some(translation) = &mut self.translation {
            // **An end is matched to the split it ends.** A transfer deletes the engine call the split was on,
            // and its end can reach this call after the next split has started (or, when siphon-sip loses its
            // own race, never). An end for a split already closed here, or for one that is not the current
            // one, says nothing about the current split: it must not end, detach or recount it.
            let is_current = translation.current_stream.as_deref() == Some(stream_id);
            // After a switch-off no intent is left, so an end that is not the current split's can only be one
            // that was taken down on purpose.
            let stale = !is_current
                && (translation.last_closed_stream.as_deref() == Some(stream_id)
                    || translation.current_stream.is_some()
                    || self.media.translation.is_none());
            if stale {
                if translation.awaiting_end.as_deref() == Some(stream_id) {
                    translation.awaiting_end = None;
                }
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    stream_id,
                    reason,
                    "a split that was already replaced ended; the call's current split is untouched"
                );
                return None;
            }
            if let Some(started) = translation.stretch_started.take() {
                translation.secs += now.duration_since(started).as_secs().max(0);
            }
            translation.end_reason = Some(reason.to_owned());
            translation.last_closed_stream = translation.current_stream.take();
        }
        self.meter_the_translation(services);
        if let Some(intent) = &mut self.media.translation {
            intent.attached = false;
        }
        if !isolated {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                reason,
                "the translation ended and the parties can hear each other"
            );
            return None;
        }
        tracing::error!(
            sip_call_id = self.sip_call_id,
            reason,
            "the translation ended and left the parties isolated from each other; stopping the split so \
             they hear each other again"
        );
        match self.control.detach_split().await {
            Ok(()) => {
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    reason,
                    "the split was stopped and the call carries on untranslated"
                );
                None
            }
            Err(VerbError::Gone) => None,
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    reason,
                    %error,
                    "the split could not be stopped, so the parties cannot hear each other and nothing \
                     can fix that; ending the call"
                );
                Some(Event::CommandFailed {
                    reason: format!(
                        "the translation ended ({reason}) and the call could not be made audible again: {error}"
                    ),
                })
            }
        }
    }

    /// Split the call at a connecting dial's answer, which is the only event that says its two parties exist.
    ///
    /// siphon-sip publishes `ChannelBridged` for a bridge (a dial placed for a caller the flow had already
    /// answered, a transfer) and not for a dial that connects a caller nothing had answered: there the pair
    /// is an ordinary two-leg call from the answer on, and `DialAnswered` is all there is. Without this a
    /// Translate step before a ring would never start. A bridging dial is left to `media_session_replaced`,
    /// which `answer_event` knows by the caller having been anchored.
    pub(super) async fn start_the_split_at_the_answer(&mut self, services: &Services) {
        if !std::mem::take(&mut self.pair_formed_without_a_bridge_event)
            || self.media.translation.is_none()
        {
            return;
        }
        self.prepare_the_translation(services).await;
        match self.media.start_split(self.control).await {
            Some(media_intent::Reattached::Translation) => tracing::info!(
                sip_call_id = self.sip_call_id,
                "the dial was answered, so its two parties are handed to the translator"
            ),
            Some(media_intent::Reattached::Lost { what, reason }) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    what,
                    reason,
                    "the call is NOT being translated: the engine would not split it once it was answered"
                );
                self.translation_refused();
            }
            _ => {}
        }
    }

    /// Split the call again after a transfer, which siphon-sip announces as `PeerReplaced` and not as a bridge.
    ///
    /// It detaches a split before it re-bridges (reported as `detached`, which leaves nobody isolated), so what
    /// is attached has to be asked for again against the new pairing, and the callee named in the brief is now
    /// the party the caller was handed to.
    pub(super) async fn start_the_split_after_a_replacement(
        &mut self,
        target_sip_call_id: &str,
        services: &Services,
    ) {
        if self.media.translation.is_none() {
            return;
        }
        let now = services.clock.now();
        if let Some(translation) = &mut self.translation {
            translation.connected_leg = Some(target_sip_call_id)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            translation.awaiting_end = None;
            // A transfer replaces the leg, which deletes the engine call the split was on. If its end never
            // arrived the split is closed here: its seconds count up to now, its reason is `call_deleted`, and
            // **nothing is detached**, because the engine call is gone and a detach would fail, which hangs
            // the call up.
            if let Some(started) = translation.stretch_started.take() {
                translation.secs += now.duration_since(started).as_secs().max(0);
                translation.end_reason = Some("call_deleted".to_owned());
                translation.last_closed_stream = translation.current_stream.take();
                if let Some(intent) = &mut self.media.translation {
                    intent.attached = false;
                }
            }
        }
        self.meter_the_translation(services);
        self.prepare_the_translation(services).await;
        match self.media.start_split(self.control).await {
            Some(media_intent::Reattached::Translation) => tracing::info!(
                sip_call_id = self.sip_call_id,
                "the call's leg was replaced, so its two parties are handed to the translator again"
            ),
            Some(media_intent::Reattached::Lost { what, reason }) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    what,
                    reason,
                    "the call is NOT translated after the transfer: the engine would not split it again"
                );
                self.translation_refused();
            }
            _ => {}
        }
    }

    /// A translation that was asked for and never ran is on the record as refused, so the call's history does
    /// not read as one that was never meant to be translated.
    pub(super) fn translation_refused(&mut self) {
        if let Some(translation) = &mut self.translation {
            translation.end_reason = Some("refused".to_owned());
        }
    }

    /// Who holds the call's translation slot: this process, which the cluster counts only while it beats, so a
    /// node that dies does not leave its calls counted. See [`siphon_pbx_core::translation_limits`].
    fn slot_owner<'a>(
        &self,
        services: &'a Services,
    ) -> siphon_pbx_core::translation_limits::Owner<'a> {
        siphon_pbx_core::translation_limits::Owner {
            node: services.live_calls.node(),
            instance: services.live_calls.instance(),
        }
    }

    /// Count the translated seconds that have not been counted yet, for the organisation, on
    /// `siphon_pbx_translation_seconds_total`. Called wherever a stretch closes, and once more as the call
    /// ends for one still running; a second call with nothing new adds nothing.
    fn meter_the_translation(&mut self, services: &Services) {
        let now = services.clock.now();
        let Some(translation) = &mut self.translation else {
            return;
        };
        let running = translation
            .stretch_started
            .map_or(0, |started| now.duration_since(started).as_secs().max(0));
        let total = translation.secs + running;
        let new = total - translation.metered_secs;
        if new > 0 {
            services
                .translation
                .metered(&translation.tenant, u64::try_from(new).unwrap_or(0));
            translation.metered_secs = total;
        }
    }

    /// Let go of the slot `token`'s session holds. A failure is loud and not fatal to the call: the slot is
    /// bounded by the session's own expiry and by its process's liveness, so it cannot be held for ever.
    async fn release_the_translation_slot(&self, token: &str, services: &Services) {
        if let Err(error) = services.translation.release(token).await {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                %error,
                "the call's translation slot could not be released; it frees when the session expires"
            );
        }
    }

    /// The call is over: count a stretch still running and let go of the slot, whichever way the call ended.
    /// Idempotent, as the other ways to release are.
    pub(super) async fn finish_the_translation(&mut self, services: &Services) {
        // A stretch still running ends with the call, here, so the seconds the record keeps and the seconds
        // counted on the metrics are one number read at one moment (the record reads this and not the clock).
        let now = services.clock.now();
        if let Some(translation) = &mut self.translation
            && let Some(started) = translation.stretch_started.take()
        {
            translation.secs += now.duration_since(started).as_secs().max(0);
            translation
                .end_reason
                .get_or_insert_with(|| "call_ended".to_owned());
            translation.last_closed_stream = translation.current_stream.take();
        }
        self.meter_the_translation(services);
        if let Some(token) = self
            .translation
            .as_ref()
            .map(|translation| translation.token.clone())
        {
            self.release_the_translation_slot(&token, services).await;
        }
    }

    /// What the call's record keeps of its translation, read as the call ends.
    pub(super) fn translation_record(
        &self,
        now: jiff::Timestamp,
    ) -> Option<siphon_pbx_core::calls::TranslationRecord> {
        let translation = self.translation.as_ref()?;
        // A stretch still running as the call ends is counted up to now, and ends with the call.
        let (secs, end_reason) = match translation.stretch_started {
            Some(started) => (
                translation.secs + now.duration_since(started).as_secs().max(0),
                translation
                    .end_reason
                    .clone()
                    .or_else(|| Some("call_ended".to_owned())),
            ),
            None => (translation.secs, translation.end_reason.clone()),
        };
        Some(siphon_pbx_core::calls::TranslationRecord {
            secs: u32::try_from(secs).unwrap_or(u32::MAX),
            end_reason,
        })
    }

    /// Where this call's translation stands, as the registry tells the console.
    pub(super) fn translation_state(&self) -> TranslationState {
        if self
            .media
            .translation
            .as_ref()
            .is_some_and(|intent| intent.attached)
        {
            TranslationState::On
        } else if self
            .translation
            .as_ref()
            .is_some_and(|translation| translation.awaiting_end.is_some())
        {
            TranslationState::Ending
        } else {
            TranslationState::Off
        }
    }

    /// Carry out a request to switch the call's translation and answer it. The one thing it can hand the flow is
    /// the event that ends the call, when a switch-off could not take the split down.
    pub(super) async fn answer_a_translation_request(
        &mut self,
        request: siphon_pbx_core::live_call_registry::TranslationRequest,
        caller_extension: Option<&ExtensionId>,
        services: &Services,
        tenant: &TenantId,
    ) -> Option<Event> {
        let (reply, event) = self
            .switch_translation(
                request.on,
                request.languages,
                &request.by,
                caller_extension,
                services,
                tenant,
            )
            .await;
        let _ = request.reply.send(reply);
        event
    }

    /// Switch the call's translation on or off because somebody asked, and say how it went.
    ///
    /// **The reply is the engine's answer, not a promise.** It is sent only after the split was accepted or
    /// refused, and a refusal leaves the call exactly as it was: direct, with no intent left behind that a later
    /// bridge would act on. A switch-off that cannot be carried out is the one case that gives the flow an
    /// event, because a split whose state is unknown is not something a call can be left in (see
    /// [`Self::translation_ended`], which ends the call for the same reason).
    async fn switch_translation(
        &mut self,
        on: bool,
        languages: TranslationLanguages,
        by: &str,
        caller_extension: Option<&ExtensionId>,
        services: &Services,
        tenant: &TenantId,
    ) -> (TranslationReply, Option<Event>) {
        if on {
            let reply = self
                .switch_translation_on(languages, by, caller_extension, services, tenant)
                .await;
            (reply, None)
        } else {
            self.switch_translation_off(by, services).await
        }
    }

    async fn switch_translation_on(
        &mut self,
        languages: TranslationLanguages,
        by: &str,
        caller_extension: Option<&ExtensionId>,
        services: &Services,
        tenant: &TenantId,
    ) -> TranslationReply {
        let refused = |refusal| TranslationReply::Refused(refusal);
        // Not connected until the pair is on the engine: an answered dial placed for a caller already anchored is
        // followed by the bridge, whose re-attach would take down a split asked for in between.
        if !self.bridged || self.awaiting_the_bridge {
            return refused(TranslationRefusal::NotConnected);
        }
        if self.bot_attached || self.consult.is_some() {
            return refused(TranslationRefusal::NotTwoParty);
        }
        if self
            .media
            .translation
            .as_ref()
            .is_some_and(|intent| intent.attached)
        {
            return refused(TranslationRefusal::AlreadyOn);
        }
        // A Translate step already opened this call's session, and its split was refused or has ended: asking
        // again uses the session it has. Otherwise a session is opened now, from the languages the two
        // extensions' users have said (there is no step to name them).
        let previous = if self.media.translation.is_some() && self.translation.is_some() {
            None
        } else {
            match self
                .open_a_session_mid_call(languages, caller_extension, services, tenant)
                .await
            {
                Ok(previous) => Some(previous),
                Err(refusal) => return refused(refusal),
            }
        };
        self.prepare_the_translation(services).await;
        match self.media.start_split(self.control).await {
            Some(media_intent::Reattached::Translation) => {
                tracing::info!(
                    sip_call_id = self.sip_call_id,
                    by,
                    "translation was switched on mid-call and the engine split the call"
                );
                TranslationReply::Switched
            }
            Some(media_intent::Reattached::Lost { what, reason }) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    by,
                    what,
                    reason,
                    "translation was asked for mid-call and the engine would not split the call; it stays direct"
                );
                if let Some(previous) = previous {
                    // Nothing was started: no intent for a later bridge to act on, and the record as it was.
                    // The session opened for this attempt is let go of with its slot.
                    if let Some(attempt) = self.translation.take() {
                        self.release_the_translation_slot(&attempt.token, services)
                            .await;
                    }
                    self.media.translation = None;
                    self.translation = previous;
                } else {
                    self.translation_refused();
                }
                refused(TranslationRefusal::Engine { reason })
            }
            _ => refused(TranslationRefusal::Failed {
                reason: "the call carries no translation to start".to_owned(),
            }),
        }
    }

    /// Open the session a mid-call switch-on needs and record the intent, or say why it cannot. Returns what
    /// the call kept of an earlier translation (switched off since), so a refused split can put it back.
    async fn open_a_session_mid_call(
        &mut self,
        languages: TranslationLanguages,
        caller_extension: Option<&ExtensionId>,
        services: &Services,
        tenant: &TenantId,
    ) -> Result<Option<TranslationCall>, TranslationRefusal> {
        let failed = |what: &str, error: &siphon_pbx_core::Error| TranslationRefusal::Failed {
            reason: format!("{what}: {error}"),
        };
        match services.translation.available(tenant).await {
            Ok(true) => {}
            Ok(false) => return Err(TranslationRefusal::NoTranslator),
            Err(error) => {
                tracing::error!(sip_call_id = self.sip_call_id, %error, "the organisation's translator could not be looked up");
                return Err(failed("the translator could not be looked up", &error));
            }
        }
        let caller_holder = match caller_extension.filter(|_| languages.caller.is_none()) {
            Some(extension) => services
                .translation
                .holder_of(tenant, extension.as_str())
                .await
                .map_err(|error| failed("the caller's user could not be looked up", &error))?,
            None => None,
        };
        let callee_number = self
            .transferred_to
            .clone()
            .or_else(|| self.legs.answered_extension().map(str::to_owned));
        let callee_holder = match callee_number
            .as_ref()
            .filter(|_| languages.callee.is_none())
        {
            Some(number) => services
                .translation
                .holder_of(tenant, number)
                .await
                .map_err(|error| failed("the callee's user could not be looked up", &error))?,
            None => None,
        };
        let spoken = |holder: Option<&siphon_pbx_core::translation_sessions::Holder>, side| {
            holder
                .and_then(|holder| holder.language.as_deref())
                .ok_or(TranslationRefusal::LanguageUnknown { side })
                .and_then(|tag| {
                    siphon_pbx_flow::ids::LanguageTag::parse(tag).map_err(|error| {
                        TranslationRefusal::Failed {
                            reason: error.to_string(),
                        }
                    })
                })
        };
        // What the request names wins over what a user has said; only a party it leaves out is looked up.
        let caller_language = match languages.caller {
            Some(language) => language,
            None => spoken(caller_holder.as_ref(), Side::Caller)?,
        };
        let (callee_language, callee_named) = match languages.callee {
            Some(language) => (language, true),
            None => (spoken(callee_holder.as_ref(), Side::Callee)?, false),
        };
        let caller = siphon_pbx_core::translation_sessions::Party {
            role: siphon_pbx_core::translation_sessions::Role::Caller,
            name: Some(self.caller_name.clone()).filter(|name| !name.is_empty()),
            number: Some(self.caller_number.clone()).filter(|number| !number.is_empty()),
            language: caller_language.to_string(),
            sip_call_id: Some(self.sip_call_id.to_owned()),
        };
        let opened = match services
            .translation
            .open(tenant, self.sip_call_id, &caller, self.slot_owner(services))
            .await
        {
            Ok(Opening::Opened(opened)) => opened,
            Ok(Opening::NoTranslator) => return Err(TranslationRefusal::NoTranslator),
            Ok(Opening::LimitReached(reached)) => {
                tracing::warn!(
                    sip_call_id = self.sip_call_id,
                    organisation = %tenant,
                    scope = ?reached.scope,
                    limit = reached.limit,
                    "{reached}, so translation was not switched on mid-call: the call stays direct"
                );
                return Err(TranslationRefusal::LimitReached(reached));
            }
            Err(error) => {
                tracing::error!(sip_call_id = self.sip_call_id, %error, "a translation session could not be opened mid-call");
                return Err(failed("a translation session could not be opened", &error));
            }
        };
        let previous = self.translation.take();
        let carried = previous.as_ref();
        self.media.translation = Some(media_intent::Translation::new(
            opened.ws_uri,
            opened.sample_rate,
        ));
        self.translation = Some(TranslationCall {
            tenant: tenant.clone(),
            token: opened.token,
            // A language the request named is the callee's whoever answers; one found on the answering user is
            // looked for again after a transfer, with this as what is spoken until it is found.
            callee_language: if callee_named {
                siphon_pbx_flow::model::CalleeLanguage::Fixed {
                    language: callee_language,
                }
            } else {
                siphon_pbx_flow::model::CalleeLanguage::AnsweringUser {
                    fallback: callee_language,
                }
            },
            stretch_started: None,
            secs: carried.map_or(0, |earlier| earlier.secs),
            metered_secs: carried.map_or(0, |earlier| earlier.metered_secs),
            end_reason: None,
            connected_leg: None,
            current_stream: None,
            last_closed_stream: carried.and_then(|earlier| earlier.last_closed_stream.clone()),
            awaiting_end: None,
        });
        Ok(previous)
    }

    async fn switch_translation_off(
        &mut self,
        by: &str,
        services: &Services,
    ) -> (TranslationReply, Option<Event>) {
        let Some(attached) = self
            .media
            .translation
            .as_ref()
            .map(|intent| intent.attached)
        else {
            return (
                TranslationReply::Refused(TranslationRefusal::AlreadyOff),
                None,
            );
        };
        let now = services.clock.now();
        if attached {
            match self.control.detach_split().await {
                Ok(()) => {}
                Err(VerbError::Gone) => return (TranslationReply::AlreadyGone, None),
                Err(error) => {
                    tracing::error!(
                        sip_call_id = self.sip_call_id,
                        by,
                        %error,
                        "the split could not be stopped, so the parties cannot hear each other and nothing \
                         can fix that; ending the call"
                    );
                    return (
                        TranslationReply::Refused(TranslationRefusal::Failed {
                            reason: error.to_string(),
                        }),
                        Some(Event::CommandFailed {
                            reason: format!(
                                "translation was switched off and the call could not be made audible again: {error}"
                            ),
                        }),
                    );
                }
            }
        }
        // Whatever was waiting for a bridge is cancelled with it: with no intent left, a re-bridge or a
        // transfer does not split the call again.
        self.media.translation = None;
        if let Some(translation) = &mut self.translation {
            if let Some(started) = translation.stretch_started.take() {
                translation.secs += now.duration_since(started).as_secs().max(0);
            }
            translation.end_reason = Some("switched_off".to_owned());
            translation.last_closed_stream = translation.current_stream.take();
            translation.awaiting_end = translation.last_closed_stream.clone();
        }
        self.meter_the_translation(services);
        // Switched off, the call no longer holds a slot: the organisation's next call may be translated. A
        // switch-on asks for one again, under the caps as they are then.
        if let Some(token) = self
            .translation
            .as_ref()
            .map(|translation| translation.token.clone())
        {
            self.release_the_translation_slot(&token, services).await;
        }
        tracing::info!(
            sip_call_id = self.sip_call_id,
            by,
            "translation was switched off and the parties hear each other directly"
        );
        (TranslationReply::Switched, None)
    }
}
