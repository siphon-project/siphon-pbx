//! What a call has asked the media engine to attach to its audio, and how that survives a bridge.
//!
//! # The problem this exists for
//!
//! Every attachment on a call's audio — a recording, a transcript's tee — is made against the media
//! engine's **session** for that call, not against the call. A call's session is not stable. When a flow
//! answers a caller to play it something, the engine holds one session for that one party; when the flow
//! then rings a phone and the phone answers, siphon-sip bridges them by building a **fresh** engine
//! session for the pair and deleting the one the caller had.
//!
//! Verified in siphon-sip 1.12.0's source rather than inferred, because the behaviour is silent:
//!
//! * `bridge_media_plan` (`src/b2bua/bridge.rs`) emits `StopPlayback`, `DetachTee`, `DetachBridge` and
//!   an `Offer` on a freshly minted engine call-id. It has **no step for a recording at all** — neither
//!   `LegMedia` nor `MediaSession` has a recording field, so siphon-sip cannot know one is running.
//! * The recording dies anyway, because `bridge_adopt_media` retires the caller's old session and
//!   `bridge_delete_sessions` deletes it, and the engine's `delete` calls
//!   `stop_wav_recordings_for_call(call_id, RecordingEndReason::CallEnded)`.
//! * So **nothing is detached and nothing is moved: the thing the attachment was attached to is thrown
//!   away.** There is no verb that moves an attachment between sessions, and no append — asking again
//!   produces a new attachment with a new id writing a new file.
//! * The only signal a controller gets is the engine's own `RecordingFinished` carrying
//!   `reason: "call_ended"`, delivered on a channel that is alive and bridged. It is actively
//!   misleading, which is why this module does not try to read the state back and instead *remembers
//!   what was asked for*.
//!
//! # The mechanism
//!
//! [`MediaIntents`] is the set of attachments a call wants, held by the call's own actor. It is
//! re-applied at exactly one moment: when the engine's session for the call has been replaced.
//!
//! **That moment is `ChannelBridged`, and the choice is load-bearing.** `DialAnswered` arrives first and
//! is the obvious candidate, and it is the wrong one: at that point the bridge has not formed, so an
//! attachment asked for there would land on the session that is about to be deleted and die a second
//! time. In `bridge_complete` (`src/dispatcher/b2bua/bridge.rs`) `bridge_adopt_media` runs *before*
//! `ChannelBridged` is published, so by the time that event reaches a controller the fresh session is
//! already the one the call's SIP Call-ID resolves to. Re-asking then is race-free.
//!
//! **Re-asking works because siphon-sip resolves a media verb by SIP Call-ID**, not by engine call-id:
//! `record_start` goes through `b2bua_media_target(&channel.sip_call_id)` to
//! `rtpengine_sessions.get(sip_call_id).rtpengine_id()`, and the bridge re-inserted that entry pointing
//! at the fresh id. `attach_ws_tee` resolves identically, which is why a tee can use this unchanged.
//!
//! # Adding an attachment (read this before building a second mechanism)
//!
//! A tee for live transcription is the same shape and must use this rather than its own copy. Three
//! changes, and the hard parts are already done and tested:
//!
//! 1. Add a field to [`MediaIntents`], beside [`MediaIntents::recording`], and include it in
//!    [`MediaIntents::any`].
//! 2. Add a variant to [`Reattached`] for what became of it, and an arm to
//!    [`MediaIntents::reattach`] that asks for it again and answers with that variant.
//! 3. Nothing else. The event, the `CallInput` variant, the single call site in [`crate::actor`], the
//!    stop-before-restart that keeps the re-offer path from leaving two running, and the test that
//!    proves a replaced session is re-attached to — with its control proving nothing re-attaches
//!    without a bridge — all exist and cover a new attachment as they stand.
//!
//! Two upstream facts worth having before you do, both read in siphon-rtp 0.12.1's source:
//!
//! * **A recording and a tee may be on one call together.** They are built from the same sinks on the
//!   same post-decode fan-out (`begin_wav_recording` literally constructs the tee's own `WsTeeSink`),
//!   but carry different tags (`recording_id` against `tee-{call_id}`) and hold the pipeline under
//!   different reasons (`PromotionReason::AudioRecording` against `::WsTee`) — deliberately, so that
//!   stopping one cannot demote the other's pipeline out from under it. Neither consults the other.
//! * **That holds on a crypto bridge too, as of 0.12.1, and it did not before.** A bridged call is
//!   tapped at its plaintext, and the endpoint used to hold a single tap that every attach replaced and
//!   every detach cleared — so a recording and a tee on one bridged call would have silenced each other.
//!   It now holds a set keyed by the consumer's own tag (`rec-{n}` against `tee-{call_id}#{n}`), so the
//!   two coexist and each is removed by its own tag. This mattered the moment recording a crypto bridge
//!   stopped being refused, and upstream fixed both halves in the same release.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::Error;

use crate::control::{CallControl, RecordingKind, TeeShape, VerbError};
use crate::recordings::Recordings;

/// One part of a call's recording that the media engine has been asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPart {
    /// The engine's own id for it, which is what stops it.
    pub id: String,
    /// The name the file is written under, and the key it is stored by.
    pub key: String,
    /// Which part of the call it is, counting from one.
    pub position: i32,
    /// When the engine accepted it, on the injected clock.
    pub started_at: jiff::Timestamp,
}

/// A part the engine has finished writing, waiting to be imported when the call ends.
///
/// The file is left on the volume until then rather than imported as each part closes, so that only one
/// part's audio is ever in memory. A part can be an hour long, so holding every part of a long call to
/// write them together would be a real amount of memory for no benefit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenPart {
    pub key: String,
    pub position: i32,
    pub started_at: jiff::Timestamp,
    /// What the engine itself said it wrote. Kept for the log line only — what is stored is measured
    /// from the samples, because a header with nothing behind it is exactly what a refused media gate
    /// produces and it reads as a complete file.
    pub engine_duration_ms: u64,
}

/// The call's own recording, while the flow has asked for one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recording {
    /// The ceiling each part is asked for, from the flow's Record step.
    pub max_secs: u32,
    /// The part the engine is writing now, while one is open.
    pub open: Option<OpenPart>,
    /// The parts it has finished, in order.
    pub written: Vec<WrittenPart>,
    /// Why the call stopped being recorded, once it has, and while the call is still up.
    ///
    /// Set when a part could not be started again after the session was replaced. It is the honest
    /// answer to "why does this recording end before the call did", and it is kept rather than merely
    /// logged because the call record is what an operator reads weeks later.
    pub stopped_because: Option<String>,
    /// Whether the recording was stopped on request (a bot's), so that nothing starts another part of it. The parts
    /// already written are kept and imported when the call ends, exactly as for a call that was recorded to
    /// its end; this only ends the *asking*. Without it a bridge after the stop would re-attach the
    /// recording the bot had just ended.
    pub stopped: bool,
}

impl Recording {
    pub fn new(max_secs: u32) -> Self {
        Self {
            max_secs,
            open: None,
            written: Vec::new(),
            stopped_because: None,
            stopped: false,
        }
    }

    /// Which part the next one is: one past however many have been asked for.
    ///
    /// Counted from what has been *asked for* rather than from what was written, so a part that was
    /// started and turned out to hold nothing still consumes its number. Two parts sharing a number
    /// would collide on the table's primary key and the second would be silently dropped.
    fn next_position(&self) -> i32 {
        let asked = self.written.len() + usize::from(self.open.is_some());
        i32::try_from(asked).unwrap_or(i32::MAX - 1) + 1
    }
}

/// The name the call's transcript copy is started under.
///
/// A call can carry several tees at once (siphon-sip 1.25.1, siphon-rtp 1.9.0, at most four), each addressed
/// by the `stream_id` it was started with: starting one that is already running re-points only that one, and
/// stopping one leaves the others. The ids are fixed per purpose rather than minted per call, because the
/// engine scopes them to the call already, and a stable name is what lets the engine's own start and end
/// events be routed back to the copy they belong to. Both are inside the 1 to 64 bytes of
/// `[A-Za-z0-9._:-]` the engine takes.
pub const TRANSCRIPT_STREAM_ID: &str = "pbx-transcript";

/// The name a Listen step's copy is started under. See [`TRANSCRIPT_STREAM_ID`].
pub const LISTEN_STREAM_ID: &str = "pbx-listen";

/// A copy of the call's audio, while the flow has asked for one: a transcript's or a listener's.
///
/// **The tee is why re-attaching is not a repair but the only way the feature works at all.** A tee on
/// the anchored leg carries the caller alone — the engine degrades `direction: both` to caller-only on a
/// call with one party, and sends no comfort silence for a leg that is not there — so the two-party audio
/// only ever exists after the bridge, which is precisely what takes the tee off. Re-issuing it is the
/// moment a transcript of a conversation can begin.
///
/// **Each copy has its own `stream_id`** ([`TRANSCRIPT_STREAM_ID`], [`LISTEN_STREAM_ID`]), so a call can hold a
/// transcript and a listener together and every verb and event names the one it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tee {
    /// The name the engine knows this copy by: what it is started, stopped and reported under.
    pub stream_id: &'static str,
    /// The address the engine dials, kept for the whole call. The same session token either side of a
    /// bridge, deliberately: the transcript belongs to the call rather than to one stretch of its audio,
    /// and minting a second session would post two transcripts of the same conversation.
    pub ws_uri: String,
    /// Whether this side believes a tee is attached right now.
    ///
    /// Needed because attaching twice without a detach in between leaves the **new** tee silent at
    /// siphon-rtp 0.11.0 — the replace tears down after the new sinks are installed, and both carry the
    /// same `tee-<call-id>` tag — so a re-issue detaches first whenever this is true rather than leaning
    /// on the engine's documented replace.
    pub attached: bool,
    /// Whether the flow asked for the copy before the call had any audio, so it has yet to be started.
    ///
    /// A Transcribe step at the top of a flow runs before anything has answered the call, and the engine
    /// has nothing to attach a tee to until something does. That is not a refusal: the copy starts at the
    /// answer. It is a flag of its own rather than read off `attached`, which is also false between a
    /// bridge taking a tee down and the session's replacement putting it back — and starting one in that
    /// window would be a second attach beside the one about to happen.
    pub waiting_for_audio: bool,
    /// How the engine is asked to shape it: a transcript's, or what a Listen step chose.
    pub shape: TeeShape,
    /// Whether the copy is stood down because a voice bot holds the caller's leg.
    ///
    /// The engine refuses a tee on a taken-over call (`a WebSocket-takeover call (ws_uri) has no relay path
    /// to tee`, siphon-rtp `engine/tee.rs`) and refuses a takeover on a teed one (`ws-takeover-call-is-held`),
    /// so the copy is **detached before a bot is given the leg** and asked for again when the bot lets go
    /// ([`MediaIntents::resume_the_listener`]). While it is set nothing re-attaches the tee, a bridge included:
    /// the intent is kept, the audio is simply not being copied.
    pub paused: bool,
}

impl Tee {
    /// A transcript's copy: both parties, one channel each, at the call's own rate.
    pub fn new(ws_uri: String) -> Self {
        Self {
            stream_id: TRANSCRIPT_STREAM_ID,
            ws_uri,
            attached: false,
            waiting_for_audio: false,
            shape: TeeShape::transcript(),
            paused: false,
        }
    }

    /// A copy asked for on a call that has no audio yet, to be started when it has.
    pub fn waiting(ws_uri: String) -> Self {
        Self {
            waiting_for_audio: true,
            ..Self::new(ws_uri)
        }
    }

    /// A listener's copy, shaped as its Listen step says.
    pub fn for_a_listener(ws_uri: String, shape: TeeShape) -> Self {
        Self {
            stream_id: LISTEN_STREAM_ID,
            shape,
            ..Self::new(ws_uri)
        }
    }

    /// A listener's copy asked for on a call that has no audio yet, to be started when it has.
    pub fn a_listener_waiting(ws_uri: String, shape: TeeShape) -> Self {
        Self {
            waiting_for_audio: true,
            ..Self::for_a_listener(ws_uri, shape)
        }
    }
}

/// The translator both parties of the call are handed to, once the flow has asked for one.
///
/// **A split can only ever start at a bridge, so there is no "waiting for audio" state to carry** the way
/// [`Tee`] has: the engine refuses one on an unanswered call and on a call a bot or an announcement answered
/// (`ws-split-answer-local`), and the call has two parties only once something has bridged them. The Translate
/// step records the intent, and [`MediaIntents::reattach`] starts it at the bridge, which is also what
/// re-applies it after a transfer: siphon-sip detaches a split before any re-bridge and reports `detached`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translation {
    /// The address the engine dials, kept for the whole call. The same session token either side of a
    /// re-bridge, deliberately: the translation belongs to the call, and a second session would hand the
    /// translator two briefs for one conversation.
    pub ws_uri: String,
    /// The translator's wire rate in hertz, one of the four the engine takes.
    pub sample_rate: u32,
    /// Whether this side believes a split is on the call right now. Cleared by the engine's own end event,
    /// so a re-issue after a re-bridge does not detach a split the engine already took down.
    pub attached: bool,
}

impl Translation {
    pub fn new(ws_uri: String, sample_rate: u32) -> Self {
        Self {
            ws_uri,
            sample_rate,
            attached: false,
        }
    }
}

/// Everything attached to one call's audio at the media engine.
///
/// Held by the call's actor. See the module documentation for why this exists and how to add to it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaIntents {
    /// The call's recording. `None` when the flow never asked for one.
    pub recording: Option<Recording>,
    /// The transcript's copy of the call's audio. `None` when the flow never asked for one.
    pub transcript: Option<Tee>,
    /// The listener's copy of the call's audio. `None` when the flow never asked for one. Held beside the
    /// transcript's, not instead of it: the two are separate tees on the call.
    pub listener: Option<Tee>,
    /// The translator both parties are handed to. `None` when the flow never asked for one.
    pub translation: Option<Translation>,
}

/// What re-attaching needs from the rest of the adapter.
///
/// Passed in rather than held, so that [`MediaIntents`] stays a plain value the actor's tests can build
/// and compare without a backend.
#[derive(Clone, Copy)]
pub struct Workspace<'a> {
    /// Where the media engine writes a recording, given its key.
    pub recordings: &'a dyn Recordings,
    /// Now, on the injected clock, so a part's start time is as deterministic as every other time in
    /// this crate.
    pub now: jiff::Timestamp,
}

/// What became of one attachment when it was asked for again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reattached {
    /// It is running again, as a new part of the recording.
    Recording { position: i32 },
    /// The copy of the call's audio named `stream_id` is streaming again, now the two parties are joined.
    Tee { stream_id: &'static str },
    /// The two parties are split to the translator.
    Translation,
    /// It could not be started again, and this is why. The call is unaffected.
    Lost { what: &'static str, reason: String },
}

/// What stopping the call's recording on request came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopOutcome {
    /// A recording was on the call and has been stopped.
    Stopped,
    /// It had already been stopped on request, so nothing was done.
    AlreadyStopped,
    /// The call has no recording.
    NotRecording,
    /// The engine would not stop it, so it may still be running.
    Refused { reason: String },
}

type ReattachFuture<'a> = Pin<Box<dyn Future<Output = Vec<Reattached>> + Send + 'a>>;

impl MediaIntents {
    /// Whether anything at all is attached, and so whether a replaced session needs acting on.
    pub fn any(&self) -> bool {
        self.recording.is_some()
            || self.transcript.is_some()
            || self.listener.is_some()
            || self.translation.is_some()
    }

    /// Ask the media engine for every attachment this call wants, against whatever session it has now.
    ///
    /// Called when the engine's session for the call has been **replaced** — see the module
    /// documentation for which event that is and why no other will do. Never called on a call whose
    /// session is still the one the attachment was made against: that would start a second recording
    /// beside a perfectly good one.
    ///
    /// **Nothing here can fail the call.** A refusal is collected and returned, the caller logs it and
    /// records it against the call, and the two parties carry on talking. A recording is a record of a
    /// call and not part of it.
    pub fn reattach<'a>(
        &'a mut self,
        control: &'a dyn CallControl,
        workspace: Workspace<'a>,
    ) -> ReattachFuture<'a> {
        Box::pin(async move {
            let mut outcomes = Vec::new();
            // One arm per attachment. A new kind of attachment adds an arm here and a field above.
            if let Some(recording) = self
                .recording
                .as_mut()
                .filter(|recording| !recording.stopped)
            {
                outcomes.push(reattach_recording(recording, control, workspace).await);
            }
            // A paused copy stays paused across a bridge: whichever session the call has now, a bot
            // still holds the leg and the engine would refuse the tee.
            // Every copy the call has, each under its own `stream_id`: siphon-sip detaches all of them on a
            // bridge, so all of them are asked for again.
            for tee in [self.transcript.as_mut(), self.listener.as_mut()]
                .into_iter()
                .flatten()
                .filter(|tee| !tee.paused)
            {
                outcomes.push(reattach_tee(tee, control).await);
            }
            // Last, so a recording and a transcript are on the relay before the parties are split: they
            // keep the original voices (the engine taps before the split), and starting them after would
            // leave a stretch of the call outside both.
            if let Some(translation) = &mut self.translation {
                outcomes.push(reattach_translation(translation, control).await);
            }
            outcomes
        })
    }

    /// Start the call's recording, and only that: a Record step asking for its own attachment.
    ///
    /// **Not [`Self::reattach`], which is for a replaced session and starts everything.** A step that went
    /// through it started a second copy of whatever else the call already had on the same session, which
    /// for a recording is a second file writing the same audio and one of the two never getting a row.
    pub async fn start_recording(
        &mut self,
        control: &dyn CallControl,
        workspace: Workspace<'_>,
    ) -> Option<Reattached> {
        let recording = self.recording.as_mut()?;
        Some(reattach_recording(recording, control, workspace).await)
    }

    /// Stop the call's recording because the party serving the call asked, and keep what it recorded.
    ///
    /// The part the engine is writing is stopped **through the verb that stops a recording** and kept as a
    /// written part, which is the same thing a bridge does to the open part; the parts already written are
    /// untouched. The recording is then marked stopped so a later bridge does not start another part.
    ///
    /// **A refusal from the engine leaves everything as it was**: the recording may still be running, so it
    /// is not marked stopped and the caller is told, and may ask again. That is the opposite of the bridge's
    /// stop, which ignores a refusal because the session the part belonged to is known to be gone; here the
    /// session is the call's current one and a recording that is still running is the thing being asked about.
    pub async fn stop_recording(&mut self, control: &dyn CallControl) -> StopOutcome {
        let Some(recording) = self.recording.as_mut() else {
            return StopOutcome::NotRecording;
        };
        if recording.stopped {
            return StopOutcome::AlreadyStopped;
        }
        if let Some(open) = &recording.open {
            let id = open.id.clone();
            if let Err(error) = control.record_stop(&id).await {
                return StopOutcome::Refused {
                    reason: describe(&error),
                };
            }
            self.recording_part_finished(&id, 0);
        }
        if let Some(recording) = self.recording.as_mut() {
            recording.stopped = true;
        }
        StopOutcome::Stopped
    }

    /// Start the transcriber's copy, and only that: a Transcribe step asking for its own attachment. See
    /// [`Self::start_recording`] for why this is not [`Self::reattach`].
    pub async fn start_transcript(&mut self, control: &dyn CallControl) -> Option<Reattached> {
        let tee = self.transcript.as_mut().filter(|tee| !tee.paused)?;
        Some(reattach_tee(tee, control).await)
    }

    /// Start the listener's copy, and only that: a Listen step asking for its own attachment. A transcript
    /// already running on the call is not touched, which is the point of the two having their own `stream_id`.
    pub async fn start_listener(&mut self, control: &dyn CallControl) -> Option<Reattached> {
        let tee = self.listener.as_mut().filter(|tee| !tee.paused)?;
        Some(reattach_tee(tee, control).await)
    }

    /// Stand the listener's copy down because a voice bot is about to hold the caller's leg.
    ///
    /// Detaches it (by its own `stream_id`, so a transcript running beside it is untouched) when it is on, so
    /// the engine will give the bot the leg, and marks it paused so that nothing asks for it again until
    /// [`Self::resume_the_listener`]. A copy that is only waiting for audio is marked and left waiting.
    /// `Ok(())` when there is no listener at all. An `Err` means the engine would not take the copy off, and
    /// then **the bot must not be given the leg**: the engine would refuse it, and the copy is still running.
    pub async fn pause_the_listener(&mut self, control: &dyn CallControl) -> Result<(), String> {
        // Only the listener's. A transcript's copy is not paused for a bot: the validator refuses a bot below a
        // running transcript, and a flow published before it did meets the engine's own refusal, which says
        // so, rather than a transcript that silently stops.
        let Some(tee) = self.listener.as_mut() else {
            return Ok(());
        };
        if tee.attached {
            control
                .detach_tee(tee.stream_id.to_owned())
                .await
                .map_err(|error| describe(&error))?;
            tee.attached = false;
        }
        tee.paused = true;
        Ok(())
    }

    /// Start the listener's copy again after a bot let go of the leg, and only that. `None` when it is not
    /// paused.
    ///
    /// A copy that was still waiting for audio when it was paused stays waiting: starting it here would be
    /// the attach the engine refuses on an unanswered call.
    pub async fn resume_the_listener(&mut self, control: &dyn CallControl) -> Option<Reattached> {
        let tee = self.listener.as_mut().filter(|tee| tee.paused)?;
        tee.paused = false;
        if tee.waiting_for_audio {
            return None;
        }
        Some(reattach_tee(tee, control).await)
    }

    /// Start the translator's split, and only that: a connecting dial's answer is the first moment its two
    /// parties exist, and nothing else on the call has been taken off the relay. See [`Self::start_recording`]
    /// for why this is not [`Self::reattach`].
    pub async fn start_split(&mut self, control: &dyn CallControl) -> Option<Reattached> {
        let translation = self.translation.as_mut()?;
        Some(reattach_translation(translation, control).await)
    }

    /// Start the copies a flow asked for before the call had any audio, now that it has.
    ///
    /// Empty when nothing is waiting, which is every call but the one whose Transcribe or Listen step ran
    /// before its answer. Only the tees: a recording asked for that early is refused at its own step and
    /// leaves no intent behind, so there is never one waiting. One outcome per copy started, so a transcript
    /// and a listener that both waited are both started and each reported on, paired with the `stream_id` it
    /// was started under so a refusal can be traced to the copy it belongs to.
    pub async fn start_waiting_tees(
        &mut self,
        control: &dyn CallControl,
    ) -> Vec<(&'static str, Reattached)> {
        let mut outcomes = Vec::new();
        for tee in [self.transcript.as_mut(), self.listener.as_mut()]
            .into_iter()
            .flatten()
            .filter(|tee| tee.waiting_for_audio && !tee.paused)
        {
            let stream_id = tee.stream_id;
            outcomes.push((stream_id, reattach_tee(tee, control).await));
        }
        outcomes
    }

    /// Forget the copy started under `stream_id`, because the engine would not start it and the flow has left
    /// the step that asked: left behind, a bridge would ask for it again. The call's other copy is untouched.
    pub fn drop_the_tee(&mut self, stream_id: &str) {
        if self
            .transcript
            .as_ref()
            .is_some_and(|tee| tee.stream_id == stream_id)
        {
            self.transcript = None;
        }
        if self
            .listener
            .as_ref()
            .is_some_and(|tee| tee.stream_id == stream_id)
        {
            self.listener = None;
        }
    }

    /// Note that the part the engine was writing has finished, and keep it for importing.
    ///
    /// `engine_duration_ms` is the engine's own count. A part the engine says holds nothing is still
    /// kept here: whether that is a fault or an ordinary short part is not this type's judgement, and
    /// the import measures the file either way.
    pub fn recording_part_finished(&mut self, recording_id: &str, engine_duration_ms: u64) -> bool {
        let Some(recording) = &mut self.recording else {
            return false;
        };
        if !recording
            .open
            .as_ref()
            .is_some_and(|open| open.id == recording_id)
        {
            return false;
        }
        // Taken rather than matched-then-taken, so there is no branch here that could need an
        // `expect` for a case the check above has already ruled out.
        let Some(open) = recording.open.take() else {
            return false;
        };
        recording.written.push(WrittenPart {
            key: open.key,
            position: open.position,
            started_at: open.started_at,
            engine_duration_ms,
        });
        true
    }
}

/// Start the next part of a recording against the call's current session.
///
/// A fresh key per part, minted here and never taken from a SIP header, because each part is its own
/// file and its own row.
async fn reattach_recording(
    recording: &mut Recording,
    control: &dyn CallControl,
    workspace: Workspace<'_>,
) -> Reattached {
    let position = recording.next_position();
    let key = match siphon_pbx_core::password::random_hex(16) {
        Ok(key) => key,
        Err(error) => {
            let reason = format!("no name could be minted for the recording: {error}");
            recording.stopped_because = Some(reason.clone());
            return Reattached::Lost {
                what: "the call's recording",
                reason,
            };
        }
    };
    let path = workspace.recordings.call_path(&key);
    match control
        .record_start(path, recording.max_secs, RecordingKind::Call)
        .await
    {
        Ok(id) => {
            recording.open = Some(OpenPart {
                id,
                key,
                position,
                started_at: workspace.now,
            });
            Reattached::Recording { position }
        }
        Err(error) => {
            let reason = describe(&error);
            recording.stopped_because = Some(reason.clone());
            Reattached::Lost {
                what: "the call's recording",
                reason,
            }
        }
    }
}

/// Put the copy of the call's audio back on the relay the bridge has just re-pointed.
///
/// Detaches first whenever this side believes a tee is on, rather than leaning on the engine's
/// documented replace. That was load-bearing at 0.11.0, where a replace tore down after the new sinks
/// were installed and both carried the same tag, which left the new tee silent. 0.12.1 gives each attach
/// its own tag and attaches the new one before removing the old, so the detach is now belt-and-braces
/// rather than required; it is kept because it costs nothing and this side cannot see which engine it is
/// talking to. The detach is never fatal — it exists to make room for the attach, and the attach is what
/// anything waiting actually cares about.
async fn reattach_tee(tee: &mut Tee, control: &dyn CallControl) -> Reattached {
    // Whoever asks first settles it: a copy is no longer waiting once it has been asked for, whether the
    // answer or a bridge got there first and whether or not the engine took it.
    tee.waiting_for_audio = false;
    if tee.attached {
        if let Err(error) = control.detach_tee(tee.stream_id.to_owned()).await {
            tracing::warn!(
                %error,
                stream_id = tee.stream_id,
                "the previous copy of the call's audio could not be stopped; attaching the next one over \
                 it would leave it silent, so this is worth knowing if the transcript is short"
            );
        }
        tee.attached = false;
    }
    match control
        .attach_tee(tee.stream_id.to_owned(), tee.ws_uri.clone(), tee.shape)
        .await
    {
        Ok(()) => {
            tee.attached = true;
            Reattached::Tee {
                stream_id: tee.stream_id,
            }
        }
        Err(error) => Reattached::Lost {
            what: "the copy of the call's audio",
            reason: error.to_string(),
        },
    }
}

/// Split the two parties to the translator, now they are joined.
///
/// Detaches first whenever this side believes a split is on, for the reason [`reattach_tee`] does and with
/// the same tolerance: the detach exists to make room for the attach and is never fatal. A refused attach
/// leaves the parties talking to each other directly, which is the safe way for it to fail; what it must not
/// do is go unsaid, so it comes back as [`Reattached::Lost`] for the caller to log and record.
async fn reattach_translation(
    translation: &mut Translation,
    control: &dyn CallControl,
) -> Reattached {
    if translation.attached {
        if let Err(error) = control.detach_split().await {
            tracing::warn!(
                %error,
                "the previous split could not be stopped before the next one was asked for"
            );
        }
        translation.attached = false;
    }
    match control
        .attach_split(translation.ws_uri.clone(), translation.sample_rate)
        .await
    {
        Ok(()) => {
            translation.attached = true;
            Reattached::Translation
        }
        Err(error) => Reattached::Lost {
            what: "the translation of the call",
            reason: describe(&error),
        },
    }
}

/// Why the media engine would not record, in words an operator reading the call afterwards can act on.
///
/// **The refusal this was written for cannot happen at the pinned engine any more.** A call whose two
/// parties were both encrypted and shared a codec was relayed without ever being decoded, so there was no
/// audio for a recording to read and the engine refused outright. siphon-rtp 0.12.1 taps the plaintext at
/// each side of such a bridge and records it, and the `crypto-bridge` wording is gone from its errors, so
/// the arm below is unreachable against the digest the stack pins. It is left as the funnel every refusal
/// still passes through, and as the place the next translation goes; retiring it is a follow-up rather
/// than part of adopting a release, because its own test is what pins the shape of a translated refusal.
pub fn describe(error: &VerbError) -> String {
    match error {
        VerbError::Refused { message, .. } if message.contains("crypto-bridge") => {
            "the media engine cannot record this call: both parties are using encrypted media with the \
             same codec, so it relays their audio without ever decoding it and there is nothing to \
             record. A call with one plain-RTP party, or one where the two use different codecs, records \
             normally"
                .to_owned()
        }
        other => other.to_string(),
    }
}

/// How a failed import is reported, so the engine's file is kept rather than lost.
pub fn import_failed(error: &Error) -> String {
    format!("the recording could not be stored: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_numbered_from_one_and_a_started_part_consumes_its_number() {
        let mut recording = Recording::new(60);
        assert_eq!(recording.next_position(), 1);
        recording.open = Some(OpenPart {
            id: "r1".to_owned(),
            key: "k1".to_owned(),
            position: 1,
            started_at: jiff::Timestamp::UNIX_EPOCH,
        });
        // While one is open the next is two, so a re-attach cannot reuse a live part's number.
        assert_eq!(recording.next_position(), 2);
        assert!(recording.recording_part_finished_for_test("r1", 1_000));
        assert_eq!(recording.written.len(), 1);
        // And it is still two once that part has closed: the number is consumed by being asked for.
        assert_eq!(recording.next_position(), 2);
    }

    /// The fault this exists to keep out of the table: two parts with one number collide on the primary
    /// key and the second is dropped without a word. Counting from what was written rather than from
    /// what was asked for is exactly how that happens, so it is asserted rather than commented.
    #[test]
    fn a_part_that_held_nothing_still_consumes_its_number() {
        let mut recording = Recording::new(60);
        recording.open = Some(OpenPart {
            id: "r1".to_owned(),
            key: "k1".to_owned(),
            position: 1,
            started_at: jiff::Timestamp::UNIX_EPOCH,
        });
        // The engine wrote a header and no samples, which is what a refused media gate produces.
        assert!(recording.recording_part_finished_for_test("r1", 0));
        assert_eq!(
            recording.next_position(),
            2,
            "the empty part keeps its number"
        );
    }

    #[test]
    fn a_report_for_a_part_that_is_not_the_open_one_is_ignored() {
        let mut intents = MediaIntents {
            recording: Some(Recording::new(60)),
            ..MediaIntents::default()
        };
        // Nothing open: a late report from a part already closed must not invent one.
        assert!(!intents.recording_part_finished("r9", 500));
        intents.recording.as_mut().expect("recording").open = Some(OpenPart {
            id: "r1".to_owned(),
            key: "k1".to_owned(),
            position: 1,
            started_at: jiff::Timestamp::UNIX_EPOCH,
        });
        assert!(!intents.recording_part_finished("r9", 500));
        assert!(
            intents
                .recording
                .as_ref()
                .expect("recording")
                .open
                .is_some(),
            "the open part is untouched by another part's report"
        );
        assert!(intents.recording_part_finished("r1", 500));
    }

    /// Either attachment on its own counts, which is what makes a bridge act for a call that asked for
    /// only one of the two.
    #[test]
    fn nothing_is_attached_until_the_flow_asks() {
        assert!(!MediaIntents::default().any());
        assert!(
            MediaIntents {
                recording: Some(Recording::new(60)),
                ..MediaIntents::default()
            }
            .any()
        );
        assert!(
            MediaIntents {
                transcript: Some(Tee::new("wss://transcribe.example.com/calls".to_owned())),
                ..MediaIntents::default()
            }
            .any()
        );
        // And a translation on its own does, which is what makes a bridge act for a call whose only
        // attachment is the split.
        assert!(
            MediaIntents {
                translation: Some(Translation::new(
                    "wss://translate.example.com/call".to_owned(),
                    16_000
                )),
                ..MediaIntents::default()
            }
            .any()
        );
    }

    /// The crypto-bridge refusal is translated rather than passed through. The engine stopped emitting it
    /// at 0.12.1, which the stack now pins, so this pins the shape of a translated refusal rather than a
    /// reason an operator still meets. The control asserts that an unrelated refusal is NOT rewritten,
    /// which is what stops the translation swallowing every other reason.
    #[test]
    fn a_translated_refusal_is_explained_and_the_others_are_not_rewritten() {
        let crypto = VerbError::Refused {
            code: "bad_request".to_owned(),
            message: "recording a secure crypto-bridge call is not supported — the bridge relays \
                      ciphertext without decoding"
                .to_owned(),
        };
        let explained = describe(&crypto);
        assert!(
            explained.contains("both parties are using encrypted media"),
            "{explained}"
        );
        assert!(explained.contains("records normally"), "{explained}");

        let elsewhere = VerbError::Refused {
            code: "not_found".to_owned(),
            message: "call has no anchored media session".to_owned(),
        };
        let passed = describe(&elsewhere);
        assert!(passed.contains("no anchored media session"), "{passed}");
        assert!(
            !passed.contains("encrypted media"),
            "an unrelated refusal must not be given the crypto explanation: {passed}"
        );
    }

    impl Recording {
        /// The part-finished bookkeeping on its own, for the tests that do not need the whole set.
        fn recording_part_finished_for_test(&mut self, id: &str, duration_ms: u64) -> bool {
            let mut intents = MediaIntents {
                recording: Some(std::mem::replace(self, Recording::new(0))),
                ..MediaIntents::default()
            };
            let answered = intents.recording_part_finished(id, duration_ms);
            *self = intents.recording.expect("recording");
            answered
        }
    }
}
