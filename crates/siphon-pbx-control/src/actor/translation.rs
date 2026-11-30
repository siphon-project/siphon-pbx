//! A call's translation, as the call's own actor carries it out.
//!
//! The Translate step opens a session that names the call to the organisation's translator and records the
//! intent; the split itself starts at the bridge (`media_session_replaced`), and the engine's start and end
//! of it, the callee who answered and the seconds the call was translated are kept here. What is attached to the
//! call's audio, and re-attached after every bridge, is [`crate::media_intent::Translation`].

use super::*;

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
            .open(tenant, self.sip_call_id, &caller)
            .await
        {
            Ok(Some(opened)) => opened,
            Ok(None) => {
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
            end_reason: None,
            connected_leg: None,
            current_stream: None,
            last_closed_stream: None,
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
            let stale = !is_current
                && (translation.last_closed_stream.as_deref() == Some(stream_id)
                    || translation.current_stream.is_some());
            if stale {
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
}
