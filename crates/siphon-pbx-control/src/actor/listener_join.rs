//! A listener bringing a voice bot into the call it is listening to.
//!
//! A Listen step gives the organisation's own listener a send-only copy of a call's audio and a session token.
//! On that token the listener may ask for one of the organisation's voice bots to enter the running two-party
//! call (`POST /voice/sessions/{token}/join`): to take one party over, to join as a third voice, or to whisper
//! to one party. This is where the call's actor carries that out, and it is the only place that does.
//!
//! **Beside the flow, never through it.** A connected call is past its flow, so a join is answered by the actor
//! and the flow is never told: the executor's only part is a line in the call's path
//! ([`CallExecutor::note_beside_the_flow`]). It reuses the plumbing a voice block's bot has (the same
//! endpoint resolution, brief, session registry and [`BotLeg`]) and adds nothing second: the verbs differ
//! only in naming a party.
//!
//! **The listener's copy is left running.** A voice block's takeover has the engine refuse a tee beside it, so
//! that path stands the Listen copy down first ([`Calling::pause_the_listener`]); a join does not. siphon-rtp
//! 1.10.0 keeps every tee, and the recording, across a takeover with a party and across a join, so the
//! listener goes on hearing the call it asked a bot into.
//!
//! **A bot's failure resumes the call; it never ends it.** However the bot's turn ends (it says it is done, it
//! says it cannot serve, its connection closes), the verbs that give the call back to its two parties are
//! sent, the hold music stops, and the call goes on.

use siphon_pbx_core::call_join::{
    JoinAnswer, JoinBrief, JoinEnd, JoinMode, JoinParty, JoinPlan, JoinRefusal, JoinRequest,
    OtherParty,
};
use siphon_pbx_core::voice_sessions::SessionKind;
use siphon_pbx_flow::directory::{VoiceBotChoice, choose_voice_bot};
use siphon_pbx_flow::hold::HoldAudio;

use super::*;
use crate::control::{HoldSource, JoinedAs};

/// A bot a listener brought into the call, until its turn ends.
pub(super) struct ActiveJoin {
    /// The bot's own session, closed with the turn.
    token: SessionToken,
    /// Carries what the bot reports into this call's mailbox.
    forwarding: tokio::task::JoinHandle<()>,
    bot: VoiceBotId,
    plan: JoinPlan,
    /// The party a take-over is playing hold music to, until it stops.
    holding: Option<JoinParty>,
}

/// Carry a joined bot's reports into the call's mailbox as [`CallInput::JoinBotReported`]: its own input,
/// because a voice block's `VoiceReported` is the flow's and this is not.
pub(super) async fn forward_join_reports(
    mut reports: mpsc::Receiver<VoiceReport>,
    inputs: mpsc::Sender<CallInput>,
) {
    while let Some(report) = reports.recv().await {
        if inputs
            .send(CallInput::JoinBotReported { report })
            .await
            .is_err()
        {
            return;
        }
    }
}

/// What a joined bot is told it is for, in the field a voice bot reads as its instructions.
fn join_instructions(plan: JoinPlan, other_party: OtherParty, reason: &str) -> String {
    let why = if reason.trim().is_empty() {
        String::new()
    } else {
        format!(" The reason you were brought in: {}", reason.trim())
    };
    let what = match (plan.mode, plan.party) {
        (JoinMode::TakeOver, Some(party)) => {
            let left = match other_party {
                OtherParty::Hold => "hears hold music",
                OtherParty::Silence => "hears nothing",
            };
            format!(
                "You are taking over the {} side of a call in progress, in place of the person who was \
                 on it. The {} side {left} until you finish.",
                party.as_str(),
                party.other().as_str(),
            )
        }
        (JoinMode::Whisper, Some(party)) => format!(
            "You are whispering to the {} side of a call in progress. Only they can hear you, and you \
             hear both sides.",
            party.as_str(),
        ),
        _ => {
            "You have joined a call in progress as a third voice. Both sides can hear you, and you \
              hear both."
                .to_owned()
        }
    };
    format!(
        "{what}{why} Hang up or say you are finished when you are done; the call goes on without you."
    )
}

/// The party the engine says a take-over's bot took, as the actor reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TookParty {
    /// A party the engine named: its offerer is the caller and its answerer the callee.
    Named(JoinParty),
    /// A word this build does not know, from a newer engine.
    Unrecognised,
}

/// What an engine refusal comes to for the listener.
fn refusal_of(error: &VerbError) -> Option<(JoinRefusal, String)> {
    match error {
        // The call is over: nothing to answer, the listener is told the call ended.
        VerbError::Gone => None,
        VerbError::Refused { code, message } => {
            let refusal = match code.as_str() {
                "InvalidState" => JoinRefusal::InvalidState,
                "UnsupportedVerb" => JoinRefusal::Unsupported,
                "BadRequest" => JoinRefusal::BadRequest,
                _ => JoinRefusal::NotServed,
            };
            Some((refusal, message.clone()))
        }
        VerbError::TargetNotFound(message) | VerbError::Connection(message) => {
            Some((JoinRefusal::NotServed, message.clone()))
        }
    }
}

impl Calling<'_> {
    /// Where the callee came from, which names the media profile its leg is handed to a bot under. A call
    /// placed out through a trunk has a carrier's; any other answered call has one of the organisation's own
    /// phones'. A browser callee therefore takes the phone profile, which on an attach differs from the
    /// browser's in nothing the engine reads off it.
    fn callee_origin(&self) -> CallerOrigin {
        if self.dialling == Some(Dialling::OutThroughTrunk) {
            CallerOrigin::Elsewhere
        } else {
            CallerOrigin::RegisteredPhone
        }
    }

    fn origin_of(&self, party: JoinParty) -> CallerOrigin {
        match party {
            JoinParty::Caller => self.caller_origin,
            JoinParty::Callee => self.callee_origin(),
        }
    }

    /// Answer a join request refused, saying why in the log at the level the cause deserves.
    fn refuse_the_join(
        &self,
        request: &JoinRequest,
        reason: JoinRefusal,
        message: impl Into<String>,
    ) {
        let message = message.into();
        tracing::info!(
            sip_call_id = self.sip_call_id,
            bot = request.bot,
            mode = request.mode.as_str(),
            reason = reason.as_str(),
            message,
            "a listener's request to bring a voice bot into the call was refused; the call is as it was"
        );
        if !request
            .reply
            .answer(JoinAnswer::Refused { reason, message })
        {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                "the listener was no longer waiting for the answer to its request to join"
            );
        }
    }

    /// A listener asks for a voice bot to be brought into this call. Answered here, once the bot is on the call
    /// or the reason it is not is known, and **the call is as it was whenever it is refused**.
    ///
    /// Refused, in the order they are checked:
    ///   * `already_joined`: a bot brought in earlier has not let go;
    ///   * `not_answered`: nothing has answered the caller, so there is no audio to join;
    ///   * `bot_on_the_call`: a voice block's bot already holds the caller's leg;
    ///   * `no_answerer`: the call is answered but not bridged to a second party (a prompt, a menu, a queue);
    ///   * `call_busy`: a queue, a warm transfer's consult, a translation or a pickup owns the call's media;
    ///   * `bad_request`: a party that does not go with the mode;
    ///   * `bot_unavailable`: the bot is not one the organisation can reach;
    ///   * and the engine's own, mapped (`invalid_state`, `unsupported`, `bad_request`, `not_served`).
    pub(super) async fn listener_asks_to_join(
        &mut self,
        request: JoinRequest,
        executor: &mut CallExecutor,
        services: &Services,
        tenant: &TenantId,
        directory: &StaticDirectory,
    ) {
        if self.joined.is_some() {
            return self.refuse_the_join(
                &request,
                JoinRefusal::AlreadyJoined,
                "a bot is already on the call; it has to let go first",
            );
        }
        if !self.answered {
            return self.refuse_the_join(
                &request,
                JoinRefusal::NotAnswered,
                "the call has not been answered",
            );
        }
        if self.bot_attached || self.voice.is_some() {
            return self.refuse_the_join(
                &request,
                JoinRefusal::BotOnTheCall,
                "a voice bot already holds the call's audio",
            );
        }
        if !self.bridged {
            return self.refuse_the_join(
                &request,
                JoinRefusal::NoAnswerer,
                "the call is not connected to a second party yet",
            );
        }
        if self.queued.is_some()
            || self.consult.is_some()
            || self.translation.is_some()
            || self.pickup.is_some()
        {
            return self.refuse_the_join(
                &request,
                JoinRefusal::CallBusy,
                "the call's media is in use by a queue, a transfer, a translation or a pickup",
            );
        }
        let plan = match JoinPlan::settle(request.mode, request.party) {
            Ok(plan) => plan,
            Err(error) => {
                return self.refuse_the_join(&request, JoinRefusal::BadRequest, error.to_string());
            }
        };
        let named = VoiceBotId::from(request.bot.as_str());
        let bot = match choose_voice_bot(Some(&named), directory) {
            VoiceBotChoice::This(bot) | VoiceBotChoice::ProvidedByOperator(bot) => bot,
            VoiceBotChoice::Gone(_)
            | VoiceBotChoice::NothingConfigured
            | VoiceBotChoice::OperatorBotRequiredButNoneProvided
            | VoiceBotChoice::Ambiguous(_)
            | VoiceBotChoice::OperatorBotNamedButNoneProvided => {
                return self.refuse_the_join(
                    &request,
                    JoinRefusal::BotUnavailable,
                    "that voice bot is not one the organisation can reach",
                );
            }
        };
        let reached = match services.resolver.voice_bot(tenant, bot.as_str()).await {
            Ok(Some(reached)) => reached,
            Ok(None) => {
                return self.refuse_the_join(
                    &request,
                    JoinRefusal::BotUnavailable,
                    "that voice bot is no longer configured",
                );
            }
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    %bot,
                    %error,
                    "the address of the voice bot a listener asked to bring in could not be read"
                );
                return self.refuse_the_join(
                    &request,
                    JoinRefusal::NotServed,
                    "that voice bot's address could not be read",
                );
            }
        };
        let context = match self
            .bot_context(
                reached.context,
                &bot,
                None,
                executor.trace(),
                services,
                tenant,
            )
            .await
        {
            Ok(context) => context,
            Err(reason) => {
                return self.refuse_the_join(&request, JoinRefusal::NotServed, reason);
            }
        };
        let token = match services.voice_sessions.mint() {
            Ok(token) => token,
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    %error,
                    "a session token for a bot a listener asked to bring in could not be created"
                );
                return self.refuse_the_join(
                    &request,
                    JoinRefusal::NotServed,
                    "a voice session could not be opened",
                );
            }
        };
        let brief = SessionBrief {
            external_ref: self.external_ref.clone(),
            call_id: self.sip_call_id.to_owned(),
            instructions: join_instructions(plan, request.other_party, &request.reason),
            options: Vec::new(),
            deadline_secs: 0,
            media: reached.media,
            audio: siphon_pbx_core::voice_bot_audio::effective(reached.media, &reached.audio),
            context,
            kind: SessionKind::Join,
            web_call: self.call_facts.web_call.clone(),
            summary: None,
            join: Some(JoinBrief {
                mode: plan.mode,
                party: plan.party,
                reason: request.reason.clone(),
            }),
        };
        let owner = SessionOwner {
            tenant: tenant.clone(),
            bot: siphon_pbx_core::VoiceBotId::new(bot.as_str()),
        };
        let reports = services.voice_sessions.open(token.clone(), &owner, brief);
        let forwarding = tokio::spawn(forward_join_reports(reports, self.inputs.clone()));
        let leg = BotLeg {
            bot: bot.as_str().to_owned(),
            media: reached.media,
            audio: reached.audio,
            resumed: None,
            joined: Some(JoinedAs {
                mode: plan.mode,
                party: plan.party,
                reason: request.reason.clone(),
            }),
        };
        let ws_uri = reached.endpoint.for_call(token.as_str());
        let started = match (plan.mode, plan.party) {
            (JoinMode::TakeOver, Some(party)) => {
                self.control
                    .take_over_party(party, self.origin_of(party), leg, ws_uri)
                    .await
            }
            (JoinMode::Join, None) => {
                self.control
                    .join_bot(None, self.caller_origin, leg, ws_uri)
                    .await
            }
            (JoinMode::Whisper, Some(party)) => {
                self.control
                    .join_bot(Some(party), self.caller_origin, leg, ws_uri)
                    .await
            }
            // `JoinPlan::settle` cannot make another pairing; refused rather than assumed away.
            (mode, party) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    mode = mode.as_str(),
                    party = party.map(JoinParty::as_str),
                    "a join plan paired a mode with a party it cannot take"
                );
                forwarding.abort();
                services.voice_sessions.close(&token);
                return self.refuse_the_join(&request, JoinRefusal::BadRequest, "mode and party");
            }
        };
        if let Err(error) = started {
            forwarding.abort();
            services.voice_sessions.close(&token);
            return match refusal_of(&error) {
                None => tracing::info!(
                    sip_call_id = self.sip_call_id,
                    %bot,
                    "the call ended before a listener's bot could be brought into it"
                ),
                Some((reason, message)) => {
                    if reason == JoinRefusal::NotServed {
                        tracing::error!(
                            sip_call_id = self.sip_call_id,
                            %bot,
                            %error,
                            "the media engine could not bring a listener's bot into the call"
                        );
                    }
                    self.refuse_the_join(&request, reason, message);
                }
            };
        }
        let holding = if plan.mode == JoinMode::TakeOver && request.other_party == OtherParty::Hold
        {
            match plan.party {
                Some(party) => {
                    self.hold_the_other_party(party.other(), services, tenant)
                        .await
                }
                None => None,
            }
        } else {
            None
        };
        self.joined = Some(ActiveJoin {
            token,
            forwarding,
            bot: bot.clone(),
            plan,
            holding,
        });
        let party_said = plan
            .party
            .map_or_else(String::new, |party| format!(" ({})", party.as_str()));
        let reason_said = if request.reason.trim().is_empty() {
            String::new()
        } else {
            format!(": {}", request.reason.trim())
        };
        executor.note_beside_the_flow(
            services.clock.now(),
            format!(
                "a listener brought the voice bot {bot} onto the call, {}{party_said}{reason_said}",
                plan.mode.as_str()
            ),
        );
        tracing::info!(
            sip_call_id = self.sip_call_id,
            %bot,
            mode = plan.mode.as_str(),
            party = plan.party.map(JoinParty::as_str),
            holding = holding.map(JoinParty::as_str),
            "a listener brought a voice bot onto the call"
        );
        if !request.reply.answer(JoinAnswer::Started {
            mode: plan.mode,
            party: plan.party,
        }) {
            tracing::info!(
                sip_call_id = self.sip_call_id,
                "the listener was no longer waiting for the answer to its request to join"
            );
        }
    }

    /// Play the organisation's hold music to the party a take-over left behind, and say which party hears it.
    ///
    /// **The bot already has the other party by now, so nothing here can fail the join**: a hold that cannot
    /// be started leaves that party in silence, which is worse than music and far better than a join undone
    /// over it, and is said at error level so the silence is explained. An organisation set to silent hold
    /// plays nothing and says so.
    async fn hold_the_other_party(
        &mut self,
        party: JoinParty,
        services: &Services,
        tenant: &TenantId,
    ) -> Option<JoinParty> {
        let settings = match services.resolver.transfer_settings(tenant).await {
            Ok(settings) => settings,
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    party = party.as_str(),
                    %error,
                    "the organisation's hold music could not be read; the party a take-over left behind \
                     waits in silence"
                );
                return None;
            }
        };
        let source = match settings.hold {
            HoldAudio::Prompt { prompt } => match services.prompts.file(tenant, &prompt).await {
                Ok(path) => HoldSource::File(path),
                Err(error) => {
                    tracing::error!(
                        sip_call_id = self.sip_call_id,
                        %prompt,
                        %error,
                        "the hold prompt could not be put where the media engine reads it; the party a \
                         take-over left behind waits in silence"
                    );
                    return None;
                }
            },
            HoldAudio::Ringback { tone } => HoldSource::Tone(tone),
            HoldAudio::Silence => return None,
        };
        match self.control.hold_party(party, source).await {
            Ok(()) => Some(party),
            Err(error) => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    party = party.as_str(),
                    %error,
                    "the hold music could not be started; the party a take-over left behind waits in \
                     silence"
                );
                None
            }
        }
    }

    /// What the bot a listener brought in reported: that it is done or that it cannot serve. Either ends its
    /// turn and gives the call back; nothing else is a thing its session takes, so anything else is refused
    /// where it arrives and only logged here.
    pub(super) async fn the_joined_bot_reported(
        &mut self,
        report: VoiceReport,
        executor: &mut CallExecutor,
        services: &Services,
    ) {
        match report {
            VoiceReport::Finished => {
                self.end_the_join(JoinEnd::BotFinished, executor, services)
                    .await;
            }
            VoiceReport::Failed { reason } => {
                tracing::error!(
                    sip_call_id = self.sip_call_id,
                    reason,
                    "the voice bot a listener brought in said it could not serve the call; giving the call \
                     back to its parties"
                );
                self.end_the_join(JoinEnd::BotFailed, executor, services)
                    .await;
            }
            other => tracing::warn!(
                sip_call_id = self.sip_call_id,
                report = ?other,
                "the voice bot a listener brought in reported something its session does not take; ignored"
            ),
        }
    }

    /// The bot a listener brought in is gone: its connection closed or failed.
    /// What the engine took instead, when a listener's take-over is on the call and the engine's start event
    /// names a party other than the one asked for (or none, or one this build cannot read). `None` for a take-over
    /// that has the party it asked for, and for anything that is not a take-over.
    ///
    /// This is the engine's own word (`WsBridgeStarted.party`, siphon-sip 1.31.0), where the reply the take-over
    /// was answered with is siphon-sip's: the two are checked separately because each can be wrong alone.
    pub(super) fn a_take_over_got_another_party(&self, took: Option<TookParty>) -> Option<String> {
        let joined = self.joined.as_ref()?;
        if joined.plan.mode != JoinMode::TakeOver {
            return None;
        }
        let asked = joined.plan.party?;
        match took {
            Some(TookParty::Named(party)) if party == asked => None,
            Some(TookParty::Named(party)) => Some(format!("the {}", party.as_str())),
            Some(TookParty::Unrecognised) => Some("a party this build cannot name".to_owned()),
            None => Some("a party it did not name".to_owned()),
        }
    }

    /// The engine gave the take-over's bot a party it was not asked for: give the call back to its parties at
    /// once, so nobody is left talking to a bot they were not meant to reach.
    pub(super) async fn the_engine_gave_another_party(
        &mut self,
        took: &str,
        executor: &mut CallExecutor,
        services: &Services,
    ) {
        tracing::error!(
            sip_call_id = self.sip_call_id,
            asked = self
                .joined
                .as_ref()
                .and_then(|joined| joined.plan.party)
                .map(JoinParty::as_str),
            took,
            "the media engine gave a listener's take-over bot a party it was not asked for; giving it back"
        );
        self.end_the_join(JoinEnd::WrongParty, executor, services)
            .await;
    }

    pub(super) async fn the_joined_bot_is_gone(
        &mut self,
        reason: &str,
        executor: &mut CallExecutor,
        services: &Services,
    ) {
        tracing::error!(
            sip_call_id = self.sip_call_id,
            reason,
            "the voice bot a listener brought in is gone; giving the call back to its parties"
        );
        self.end_the_join(JoinEnd::BotGone, executor, services)
            .await;
    }

    /// End the turn of the bot a listener brought in, and give the call back to its two parties: a take-over is
    /// detached and its hold music stopped, a join or a whisper is stopped. Idempotent. **The call goes on
    /// whatever the engine says**: a refusal is said at error level, because it may mean a party is left
    /// hearing nothing, but it is never the call's end.
    ///
    /// For [`JoinEnd::CallEnded`] nothing is sent: there is no call to give back, and the verbs would only be
    /// refused.
    pub(super) async fn end_the_join(
        &mut self,
        how: JoinEnd,
        executor: &mut CallExecutor,
        services: &Services,
    ) {
        let Some(joined) = self.joined.take() else {
            return;
        };
        services.voice_sessions.close(&joined.token);
        joined.forwarding.abort();
        if how != JoinEnd::CallEnded {
            let given_back = match joined.plan.mode {
                JoinMode::TakeOver => self.control.detach_bot().await,
                JoinMode::Join | JoinMode::Whisper => self.control.end_join().await,
            };
            match given_back {
                Ok(()) => {}
                Err(VerbError::Gone) => tracing::info!(
                    sip_call_id = self.sip_call_id,
                    "the call ended while the bot a listener brought in was being let go"
                ),
                Err(error) => tracing::error!(
                    sip_call_id = self.sip_call_id,
                    bot = %joined.bot,
                    mode = joined.plan.mode.as_str(),
                    %error,
                    "the media engine would not take the voice bot a listener brought in off the call; a \
                     party may be hearing nothing"
                ),
            }
            if let Some(party) = joined.holding {
                match self.control.release_party(party).await {
                    Ok(()) | Err(VerbError::Gone) => {}
                    Err(error) => tracing::error!(
                        sip_call_id = self.sip_call_id,
                        party = party.as_str(),
                        %error,
                        "the hold music for the party a take-over left behind could not be stopped"
                    ),
                }
            }
        }
        executor.note_beside_the_flow(
            services.clock.now(),
            format!(
                "the voice bot {} a listener brought onto the call let go ({}): {}",
                joined.bot,
                joined.plan.mode.as_str(),
                how.as_str()
            ),
        );
        tracing::info!(
            sip_call_id = self.sip_call_id,
            bot = %joined.bot,
            mode = joined.plan.mode.as_str(),
            how = how.as_str(),
            "the voice bot a listener brought onto the call let go of it"
        );
    }
}
