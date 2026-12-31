//! The seam between a call's actor and the control plane.
//!
//! The verbs a call needs are a trait, so the actor is tested against a fake and only `live.rs` talks
//! to the control-plane client. The SDK's own transport abstraction is private to it, which is why
//! the seam lives here.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::voice_bot_audio::AudioSettings;
use siphon_pbx_core::voice_bot_media::BotMedia;

/// What a voice bot's leg is to be given: the preset that names the media profile, and the settings the bot
/// changes from it, which go beside the profile as siphon-sip's per-call `media_flags`
/// (`siphon_pbx_core::voice_bot_audio`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotLeg {
    /// The bot, by id: named in the warning logged where its settings cannot travel with the verb.
    pub bot: String,
    pub media: BotMedia,
    pub audio: AudioSettings,
    /// Why the caller is handed back to this bot, when they are: `metadata.resumed` in the `start` frame its
    /// socket opens with. `None` for a first attach and for a warm transfer's hand-back, whose frame is
    /// unchanged. Only an attach to a bot that already had the caller sets it.
    pub resumed: Option<siphon_pbx_flow::executor::Resumed>,
    /// Why a listener brought this bot into a call that was already running, and how: `metadata.joined` in the
    /// `start` frame its socket opens with, beside the brief it reads. `None` for every other hand-over.
    pub joined: Option<JoinedAs>,
}

/// How and why a bot was brought into a running call by a listener: what the bot's `start` frame tells it so
/// it can open with the right sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinedAs {
    pub mode: siphon_pbx_core::call_join::JoinMode,
    /// The party replaced or whispered to; `None` for a three-way join.
    pub party: Option<siphon_pbx_core::call_join::JoinParty>,
    pub reason: String,
}

/// What a party left behind by a take-over hears until the bot lets go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldSource {
    /// A prompt file on the volume the media engine reads, looped.
    File(String),
    /// A ringback preset, looped.
    Tone(String),
}

/// How a call's tee is shaped: whose audio it carries, on how many channels, and at what rate.
///
/// A transcript's copy is both parties on a channel each at the call's own rate ([`Self::transcript`]); a
/// listener's is whatever its Listen step says. Sent on the wire exactly as given, so a setting that is
/// not here is not something the engine was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeeShape {
    pub direction: siphon_pbx_flow::model::ListenDirection,
    pub channels: siphon_pbx_flow::model::ListenChannels,
    /// The wire rate, or `None` for the call's own, which is what a transcript wants: upsampling a
    /// narrowband call puts no information into it that a recogniser can use.
    pub sample_rate: Option<u32>,
}

impl TeeShape {
    /// Both parties, one channel each, at the call's own rate: what a transcript's copy has always been.
    pub const fn transcript() -> Self {
        Self {
            direction: siphon_pbx_flow::model::ListenDirection::Both,
            channels: siphon_pbx_flow::model::ListenChannels::Stereo,
            sample_rate: None,
        }
    }
}

/// Which channel of a running stereo recording one direction of an added source is summed into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedSide {
    /// Not recorded.
    None,
    /// The left channel, where a recorded call keeps its caller.
    Left,
    /// The right channel, where a recorded call keeps the other side.
    Right,
}

/// Where another call's audio is summed into a recording that is already running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourcePlacement {
    /// Where what the source's party says goes.
    pub ingress: RecordedSide,
    /// Where what the source's party is sent goes.
    pub egress: RecordedSide,
    /// Whether the recording keeps silence in place of what the recorded call is sent while the source is
    /// on, so that the hold audio the caller hears is not in the file beside the consult.
    pub mute_owner_egress: bool,
}

impl SourcePlacement {
    /// A warm transfer's consult in the caller's recording: the destination and the bot that is speaking
    /// to it both go on the right, beside the caller on the left, and the hold audio the caller is sent
    /// meanwhile is muted out of the file. The mute needs a recording that keeps what the call is sent on
    /// a channel of its own, which is what [`RecordingKind::Call`] asks for (`direction: both`, stereo).
    pub const CONSULT: Self = Self {
        ingress: RecordedSide::Right,
        egress: RecordedSide::Right,
        mute_owner_egress: true,
    };
}

/// What a recording is of, which decides how the media engine is asked to write it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingKind {
    /// A message left in a mailbox: what the caller says, as a mono WAV the mailbox serves as it is.
    Message,
    /// A recorded call: both parties, caller on the left and the other side (a bot, or the party the call
    /// was joined to) on the right, as stereo Ogg Opus.
    Call,
}

impl RecordingKind {
    /// The extension the file the engine writes carries. The engine writes to exactly the path it is
    /// given, so the name and the format it is asked for must agree.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Message => "wav",
            Self::Call => "opus",
        }
    }
}

/// Why a verb did not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerbError {
    /// The call is already gone on siphon-sip: the caller hung up, or siphon-sip's handoff deadline
    /// answered it first.
    #[error("the call is already gone")]
    Gone,
    /// The call is alive; what the verb aimed at is not there. A `dial` whose address-of-record has
    /// no registered binding, which is an extension whose phone is switched off.
    ///
    /// Its own variant because the two are the same `NotFound` on the wire, and reading a missing
    /// phone as a missing call is not a wording slip: it sends whoever is reading the log hunting
    /// for a hangup that never happened, and it would stop the flow's batch (see
    /// [`crate::actor`]'s `verb_failed`) on a caller who is still holding the line.
    #[error("the dialled target is not there: {0}")]
    TargetNotFound(String),
    /// siphon-sip refused the verb.
    #[error("siphon-sip refused it ({code}): {message}")]
    Refused { code: String, message: String },
    /// The control connection failed before a reply arrived.
    #[error("the control connection failed: {0}")]
    Connection(String),
}

/// The refusal that means "the leg is addressable, and in the wrong state for this verb **right now**".
///
/// **Spelt once, here, and never at a call site.** `live.rs` fills [`VerbError::Refused`]'s `code` with
/// the *Debug* form of the control client's own error enum, which writes this one `InvalidState` — not
/// the `invalid_state` the wire uses. So a literal anywhere else is a second spelling of a value this
/// crate does not own, and the wrong one of the two matches nothing while reading perfectly. That is not
/// hypothetical: the pickup's bridge retry was first written against the wire's spelling, the fake in
/// its unit tests was written to agree with it, both passed, and the retry never fired once on a real
/// stack. `the_state_a_retry_could_get_past_is_the_one_the_client_really_sends` in `live.rs` is what
/// binds this string to the client's own value.
const A_STATE_A_RETRY_COULD_GET_PAST: &str = "InvalidState";

impl VerbError {
    /// Whether this is siphon-sip saying the verb cannot be carried out *yet*, as opposed to not at all.
    ///
    /// The one refusal a caller may sensibly try again: a leg with an offer/answer exchange still in
    /// flight (RFC 3261 §14.1 glare) is in exactly that state, and siphon-sip's own message for it says
    /// to retry once it settles. It also covers states a retry cannot help with — a leg that has not
    /// answered, one already bridged — so a caller still has to bound its attempts.
    pub fn is_a_state_a_retry_could_get_past(&self) -> bool {
        matches!(self, Self::Refused { code, .. } if code == A_STATE_A_RETRY_COULD_GET_PAST)
    }

    /// Whether this is siphon-sip refusing a bridging dial's early offer because the caller's media session
    /// relays to another party since an earlier bridge (`invalid_state`, `reason: "caller_relaying"`,
    /// siphon-sip 1.15.1).
    ///
    /// **Read from the message, because the reason is not on the wire this crate gets.** The control client
    /// keeps a refusal's code and message and drops its `details`, so the one way to tell this refusal from
    /// every other `invalid_state` is siphon-sip's own sentence, which names the argument. It matters only to
    /// say what happened: a Microsoft Teams user cannot be rung with a delayed offer (Direct Routing takes no
    /// INVITE without SDP), so the ring fails whichever refusal it was, and this decides only whether the log
    /// says why. `an_early_offer_refusal_is_told_from_siphon_sips_own_words` in `live.rs` binds the phrase to
    /// siphon-sip's message.
    pub fn is_an_early_offer_refusal(&self) -> bool {
        matches!(self, Self::Refused { code, message }
            if code == A_STATE_A_RETRY_COULD_GET_PAST && message.contains(EARLY_OFFER_REFUSAL))
    }
}

/// The part of siphon-sip's `caller_relaying` refusal that names what was refused: the early offer. See
/// [`VerbError::is_an_early_offer_refusal`].
const EARLY_OFFER_REFUSAL: &str = "offer \"early\" needs the caller on a media session of its own";

/// Where the caller already is when a dial is placed, and so what the phone that answers is joined to.
///
/// A caller **still waiting** is *connected*: siphon-sip answers it with the winning branch's own answer
/// and the pair becomes an ordinary two-leg call. That is the better telephony wherever it is available —
/// nothing is answered before the far end picks up, and the caller hears the callee's own ringback — so a
/// flow that rings before it plays anything keeps it.
///
/// A caller the flow has **already answered and anchored** at the media engine, to play it a greeting or
/// a menu, cannot be connected: siphon-sip refuses a connecting dial on an answered call, deliberately,
/// because answering first is what that refusal exists to prevent. That refusal is also why a flow whose
/// ring came after a prompt rang nobody at all — the commonest shape a PBX flow has. Such a caller is
/// *bridged* instead: each phone is siphon-sip's own outbound leg, the caller hears a ringback on its
/// anchor from the first `180` on, and the phone that answers is joined to the caller's existing dialog.
/// `dial {on_answer: "bridge"}`, siphon-sip 1.11.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenAnswered {
    /// The caller is still waiting: its answer is the answer of whichever branch picks up.
    ConnectTheWaitingCaller,
    /// The caller has been answered and its media is anchored at the engine: the branch that picks up is
    /// bridged onto that anchor, and the caller hears a ringback until it does.
    BridgeOntoTheCallersAnchor,
    /// The same bridge, with **no ringback**: the caller already has something of its own playing on that
    /// anchor, which is what it should go on hearing while the phones alert.
    ///
    /// Its own case because the ringback is not opt-in. siphon-sip plays `DEFAULT_RINGBACK` on a bridging
    /// dial whenever `ringback` is absent (`parse_ringback`, v1.13.0: `(OnAnswer::Bridge, named) =>
    /// Ok(Some(PlayMediaSource::Tone(named.unwrap_or(DEFAULT_RINGBACK))))`), so leaving the argument out
    /// is asking for one. A queued caller is listening to the queue's hold music, and a ringback started
    /// over it supersedes that playback — the caller hears a ring cadence instead of the music, and then
    /// silence for the rest of the wait once the ring is over. `ringback: false` is what stops that, and
    /// only a bridging dial may name it at all.
    BridgeWithoutARingback,
}

/// A verb's reply, once it arrives.
pub type VerbFuture<'a> = Pin<Box<dyn Future<Output = Result<(), VerbError>> + Send + 'a>>;
pub type RecordingFuture<'a> = Pin<Box<dyn Future<Output = Result<String, VerbError>> + Send + 'a>>;

/// How a transfer's new leg is put in the place of the party it replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferVia {
    /// The party's own REFER is pending on this call and is accepted (`accept_refer`): siphon-sip answers
    /// it, dials the target and reports the outcome to the referrer on the REFER's subscription. A phone of
    /// this node's own, or the caller, asking.
    AcceptingTheRefer,
    /// No REFER is pending here: the phone asked on another node, which asked this one. The party is
    /// replaced by the target the same way (`replace_peer`), minus the `202` and the NOTIFYs, which are
    /// the other node's to send.
    ReplacingTheCallee,
}

/// What the adapter can do to one handed-over call.
pub trait CallControl: Send + Sync + 'static {
    /// The control plane's own name for this call's leg: the address every verb for it is sent to.
    ///
    /// Needed because [`Self::bridge`] is the one verb that names **two** calls, so one of them has to
    /// be named by something other than "the call this is being sent on". Opaque here — it is
    /// siphon-sip's string and nothing in this crate parses it — and it travels only from the call that
    /// owns it to the call it is to be joined to.
    fn channel_id(&self) -> &str;
    /// Join this call to `with`, another call **this same connection owns**, so the two parties can
    /// talk to each other.
    ///
    /// This call is the *anchor*: it keeps its media session, and `with`'s own is retired once the pair
    /// forms. Which way round that is matters and is not a formality — the anchor is the one whose
    /// recording and transcription attachments are re-applied afterwards, driven from the
    /// `ChannelBridged` this call receives (see [`crate::media_intent`]) — so the call with something to
    /// keep is the one that issues this.
    ///
    /// **Both calls must be answered**, and each keeps the media profile it was answered under: no
    /// `profile` is named, so the offer each leg gets is shaped by the profile that leg was anchored
    /// with and each party's ingress is pinned by its own policy. That is what makes a bridge between
    /// one of our own phones behind NAT and a carrier work in both directions without a flag that would
    /// be right for one of them and wrong for the other.
    ///
    /// **The reply is the local action, not the outcome**: it means the media has been re-pointed and
    /// the first re-INVITE is on the wire. Either party can still refuse it, which arrives as a
    /// `ChannelBridged` or `BridgeFailed` event on both channels. An `Ok` here is therefore not proof
    /// that audio meets — but it *is* proof that nothing was refused outright, which is what the caller
    /// of this needs before it tells a phone the pickup worked.
    ///
    /// Either party hanging up ends the other, which is the right policy for two people who are now on
    /// one call: siphon-sip's own default (`on_peer_hangup: "hangup"`) and the same one a bridging dial
    /// uses, so nothing is named here either.
    ///
    /// Refused `invalid_state` when a leg has not answered, is already bridged or has a re-INVITE of its
    /// own outstanding; `not_found` for a call that has gone; `forbidden` for a channel belonging to
    /// another application, which cannot happen here because both calls are ours.
    fn bridge(&self, with: String) -> VerbFuture<'_>;
    /// Start recording the call into the file at `path`, stopping after `max_secs`. `kind` says what is
    /// being recorded, which decides the format, the channels and which direction of the call is written.
    fn record_start(&self, path: String, max_secs: u32, kind: RecordingKind)
    -> RecordingFuture<'_>;
    fn record_stop(&self, recording_id: &str) -> VerbFuture<'_>;
    /// Sum another call this connection owns into `recording_id`, a recording running on this call: a warm
    /// transfer's consult, on the caller's timeline, so the recording is one part that is true to the clock.
    ///
    /// siphon-sip's `record_add_source` (1.24.0), which needs a siphon-rtp that lists `record_live_sources`
    /// (1.4.0) and answers `unsupported_verb` otherwise. The recording never ends because of the source, and
    /// `RecordingSourceRemoved` says when it comes off. A refusal leaves the recording as it was.
    fn record_add_source(
        &self,
        recording_id: &str,
        source_channel: &str,
        placement: SourcePlacement,
    ) -> VerbFuture<'_>;
    /// Take `source_channel` off `recording_id`; the recording goes on.
    fn record_remove_source(&self, recording_id: &str, source_channel: &str) -> VerbFuture<'_>;
    /// Answer the caller with its media anchored at the engine, so prompts play to it and its
    /// keypresses are heard. The first thing a flow that plays or collects does.
    ///
    /// `caller` is needed for the same reason [`Self::dial_out`] needs it, one leg further in: the media
    /// profile the answer names is what gates and aims the caller's own leg at the relay, and one of our
    /// own phones signals a LAN address it never sends from while a carrier signals an address its media
    /// really leaves. Getting it wrong here is a prompt nobody hears and a recording with no audio in it.
    /// See [`siphon_pbx_core::siphon_sip::PHONE_ANCHOR_PROFILE`].
    ///
    /// **Issued once per call and never on a call that already has an answer, which siphon-rtp 0.10.0
    /// made load-bearing.** `answer_local` used to register its single-leg call on top of whatever was
    /// there, so one sent on what was really a two-party relay cut the far party's audio and orphaned the
    /// relay's ports; it now refuses with `call-has-a-far-leg` and leaves the call untouched, and
    /// re-answering the client's own single-leg call goes through the `delete` path. Two things in this
    /// crate can send it — this verb and [`Self::answer_with_bot`] — and both are reached only while the
    /// call is unanswered: the executor asks for an answer once and remembers it, and a voice block on an
    /// answered call takes [`Self::attach_bot`] instead. The live proof that a *failed* dial leaves no far
    /// leg behind is the ring-then-voicemail scenario in the telephony e2e, where the ring builds one,
    /// nobody answers, and the mailbox then answers the caller anchored.
    fn answer_anchored(&self, caller: CallerOrigin) -> VerbFuture<'_>;
    /// Send `181 Call Is Being Forwarded` to the unanswered caller (RFC 3261 section 21.1.2, TS 24.604
    /// section 4.5.2.6.1): the call it is ringing has been aimed at another party.
    ///
    /// siphon-sip's `progress` verb with `code: 181`, carrying no body and no header: what the caller is
    /// told is that the call moved, never to whom, so a served user who withholds their identity cannot be
    /// leaked by it. Sent only while the call is unanswered, and once per diversion, before the diverted
    /// leg is placed so that no ringing of the new leg can overtake it. A refusal is logged by the caller
    /// of this and does not stop the divert: the notification is informational and the call still moves.
    fn call_is_being_forwarded(&self) -> VerbFuture<'_>;
    /// Send `180 Ringing` to the unanswered caller and nothing else: alerting, no early media, no answer.
    ///
    /// For a Prepare bot block, which keeps the caller ringing while a voice bot gets ready and answers
    /// only when a later block needs the caller answered. siphon-sip's `ring` verb (1.15.5) takes no body
    /// and refuses one, so a 180 sent here can never be early media. Sent only while the call is
    /// unanswered; a refusal is the caller of this one's to turn into the block's `unavailable` port.
    fn ring(&self) -> VerbFuture<'_>;
    /// Play a prompt to the answered caller: `path` is a WAV on the volume the media engine reads,
    /// which it opens itself and transcodes to the caller's codec.
    /// [`crate::actor::CallInput::PlaybackFinished`] follows when it ends unless it is stopped.
    ///
    /// By path rather than inline, because an inline blob cannot carry a prompt of any real length —
    /// see [`crate::prompts`] for the ceiling and why it is there.
    fn play(&self, path: String) -> VerbFuture<'_>;
    /// Play a prompt to the answered caller **over and over until something stops it**: a queue's hold
    /// music, which is the one thing a caller hears for an unbounded length of time.
    ///
    /// Its own verb rather than a count on [`Self::play`], because the two differ in what follows them
    /// and not only in how long they last. A flow's prompt is finished with
    /// [`crate::actor::CallInput::PlaybackFinished`] and the flow steps on; this one never finishes on
    /// its own, so nothing is ever waiting for it, and a flow that waited would wait for ever.
    ///
    /// `repeat: "inf"` on the control plane's `play`, which siphon-sip has constructed as
    /// `PlayRepeat::Forever` since 1.13.0. Before that it built `PlayRepeat::Times` unconditionally and
    /// the token was dropped by the argument reader, so the verb answered `ok` and the caller got one
    /// pass of the music and then permanent silence — a music-on-hold that looked wired from every
    /// vantage point except the caller's.
    fn play_looping(&self, path: String) -> VerbFuture<'_>;
    /// Play the ringback preset `tone` (`ringback_eu`, `ringback_na`, `ringback_uk`) on the answered caller's
    /// leg until something stops it: what a warm transfer holds a caller with when the organisation has no
    /// hold prompt. The same endless play as [`Self::play_looping`], with a `tone` source in place of a
    /// `file` (siphon-sip 1.23.0), and like it never finishes on its own.
    fn play_tone_looping(&self, tone: String) -> VerbFuture<'_>;
    /// Stop whatever is playing on the answered caller's leg.
    fn stop(&self) -> VerbFuture<'_>;
    /// Hang up the answered call (a BYE).
    fn hangup(&self) -> VerbFuture<'_>;
    /// Hang up with a `Reason` header value (RFC 3326), which siphon-sip puts on the BYE it sends the
    /// caller's leg of an answered call (observed on a real stack: the far leg gets a plain BYE) and ends an
    /// unanswered call with: how the caller is told the call was ended deliberately and not lost. What an administrator ending a live call uses.
    fn hangup_with_reason(&self, reason: &'static str) -> VerbFuture<'_>;
    /// End the unanswered call with this final response.
    fn reject(&self, code: u16, phrase: &'static str) -> VerbFuture<'_>;
    /// Abandon the unanswered call without answering it: no final response, no CANCEL. The state
    /// siphon-sip holds for it is released all the same, so its INVITE stops being absorbed and its
    /// reliable provisionals stop being retransmitted — answering nothing is not the same as never
    /// replying, which would leave the caller retransmitting against state siphon-sip still held
    /// (RFC 3261 §17.2.1).
    ///
    /// **One packet precedes it and is not ours to stop.** siphon-sip answers every INVITE with an
    /// automatic `100 Trying` on its way to creating the call (RFC 3261 §8.2.6.1), before any of this
    /// reaches a controller, so a dropped call is silent from this decision onward rather than from the
    /// first packet. What this withholds is the **final** response, and that is the whole of the point:
    /// a `404` is what confirms a number is not hosted here, so withholding it is what breaks
    /// per-number enumeration in a prefix sweep. It does not hide that a SIP stack is listening — the
    /// automatic `100` says so, and an open port says so anyway. Suppressing that provisional needs an
    /// upstream change; see `docs/upstream/siphon-sip-change-requests.md`.
    ///
    /// **Nothing is pinned per dropped call.** The B2BUA takes the A-leg INVITE before a server
    /// transaction exists (`dispatcher/state.rs`: "intercepts the A-leg INVITE before an IST exists"),
    /// so there is no server transaction to leave timing out; the verb removes the call actor
    /// synchronously. What remains is one entry in siphon-sip's recently-terminated Call-ID map, so a
    /// late in-dialog request gets a `481`, and that map is bounded by both a 32-second age and a
    /// 65,536-entry cap. The caller's own client transaction sits in Proceeding until its Timer B, but
    /// that is its state, not ours, and the `100` it already has stops it retransmitting the INVITE
    /// (RFC 3261 §17.1.1.2), so one probe costs us exactly one inbound packet.
    ///
    /// Only for a call that is owed nothing: siphon-sip refuses it on an answered call, whose dialog
    /// is owed a BYE (RFC 3261 §15). `reason` reaches siphon-sip's log and its CDR, which records the
    /// call as ended by the control plane with no response code.
    fn drop_call(&self, reason: &'static str) -> VerbFuture<'_>;
    /// Ring these address-of-record targets as B-legs of the caller for at most `timeout_ms`;
    /// siphon-sip forks to each registered contact and, on the first answer, joins that phone to the
    /// caller itself. The outcome arrives as events, not this reply: a ring event
    /// ([`crate::actor::CallInput::RingAnswered`] / `RingBusy` / `RingUnavailable` / `RingNoAnswer`).
    /// A reply of `Ok` only means the ring was accepted and is under way. Every ring is anchored at
    /// the relay, whatever it rings and however many targets it resolves to.
    ///
    /// `when_answered` is not a preference: a caller that has been answered and one that is still
    /// waiting are joined to the phone in two different ways, and asking for the wrong one is refused
    /// outright. See [`WhenAnswered`].
    ///
    /// `headers` ride on every branch. Empty for an ordinary ring; a divert to an extension puts the
    /// diversion headers there, so the phone can show whose call it is forwarding.
    ///
    /// `presented` is who each phone is shown as calling. See [`PresentedCaller`] for why it is named
    /// rather than left to siphon-sip, and for the one case where it is `None`.
    ///
    /// A target is a phone registered here ([`RingTarget::Aor`]), an extension's IMS line, rung back
    /// through the S-CSCF that handed the call over ([`RingTarget::Ims`]), or an extension's Microsoft Teams
    /// user ([`RingTarget::Teams`]). The media profile the dial names follows from the mix, and a Teams
    /// target names its own beside it, so one ring can reach Teams users and desk phones at once: see
    /// `live.rs`'s `ring_profile` and `teams_target`.
    ///
    /// `caller` is where the caller is, for the one target whose media profile depends on it: a Teams user,
    /// whose profile hints the caller's half when the caller is one of our phones behind NAT (see
    /// [`siphon_pbx_core::siphon_sip::PHONE_TO_TEAMS_PROFILE`]).
    #[allow(clippy::too_many_arguments)]
    fn dial(
        &self,
        targets: Vec<RingTarget>,
        timeout_ms: u64,
        headers: Vec<(String, String)>,
        presented: Option<PresentedCaller>,
        when_answered: WhenAnswered,
        caller: CallerOrigin,
    ) -> VerbFuture<'_>;
    /// Say that this call came in through Microsoft Teams, so every Contact the caller is shown from here
    /// on names the organisation's derived trunk ([`TeamsCaller`]), and a call out it places is answered
    /// back to Teams in SRTP.
    ///
    /// Said once, right after the call is resolved and before anything answers or rings for it: the host
    /// is fixed for the dialog by the first 18x or 2xx the caller is sent (siphon-sip 1.15.0), so it has to
    /// be known before either. Nothing is sent to siphon-sip by this call itself; every verb that answers
    /// or dials for the caller carries it.
    fn caller_through_teams(&self, caller: TeamsCaller);
    /// Say that this call is another node's signed hop, so every Contact the caller — that node's
    /// siphon-sip — is shown names `host`, this node's cluster address, where that node reaches it. Without
    /// it the 200 would name the address phones and carriers reach, which another node on a private network
    /// may not, and its BYE would go nowhere. Said once, before the dial that answers the hop; nothing is
    /// sent by this call itself.
    fn caller_reaches_us_at(&self, host: String);
    /// Give up on the dial still ringing for this caller, **leaving the caller alone**: every phone is
    /// CANCELled (RFC 3261 §9.1), each reported as a branch that failed `cancelled`, and the dial ends
    /// `DialFailed {code: 487}` carrying `reason` as its cause. The caller is exactly as the dial found
    /// it — answered and anchored for a bridging dial — still ours, and free to be dialled for again.
    ///
    /// **This is the primitive a queue cannot work without, and nothing else is it.** `hangup` ends the
    /// caller as well as the phones; a merely-ringing branch has a leg id but no channel to address; a
    /// second bridging dial on the same caller is refused rather than superseding the first; and letting
    /// the ring timeout run keeps the phones ringing until it passes. So without this, a caller whose
    /// maximum wait ran out — or who pressed the breakout key — left an agent's phone ringing, and the
    /// agent who picked up a moment later was bridged onto a caller already somewhere else in the flow:
    /// into a voicemail recording, or onto a prompt. siphon-sip 1.13.0.
    ///
    /// **An `Ok` means the dial is over, which is what makes it safe to act on.** siphon-sip holds the
    /// reply until the dial it ended has let go of the caller and `DialFailed` has been published
    /// (`dial_concluded`, bounded at five seconds), so after an `Ok` no answer from that dial can still
    /// arrive. Every other outcome leaves the question open and the caller's own dial outcome is what
    /// settles it: refused [`VerbError::Refused`] `invalid_state` when nothing is ringing any more, and
    /// — the case this exists to be careful about — when a phone has already answered and is being
    /// bridged, which is a caller being connected rather than a cancel that failed.
    fn cancel_dial(&self, reason: &'static str) -> VerbFuture<'_>;
    /// Place the call out through the trunks in `legs`, trying them in order until one takes it. The
    /// outcome arrives as the same events a ring does; which family the flow reads them as is the
    /// caller's business.
    ///
    /// `caller` is needed because a dial anchors **both** legs under one media profile, and the caller's
    /// leg is gated by it: one of our own phones is behind NAT and its signalled address is unusable,
    /// while a carrier forwarding a call in signals an address its media really comes from. See
    /// [`siphon_pbx_core::siphon_sip::PHONE_TO_TRUNK_PROFILE`].
    fn dial_out(
        &self,
        legs: Vec<OutboundLeg>,
        caller: CallerOrigin,
        timeout_ms: u64,
        when_answered: WhenAnswered,
    ) -> VerbFuture<'_>;
    /// Answer the caller with a voice bot as its media far side: the media engine dials `ws_uri`, decodes
    /// the leg's audio into linear PCM for the bot and encodes the bot's audio back into RTP toward the
    /// caller. The bot never sees RTP, a codec or a jitter buffer, and never touches the call.
    ///
    /// **Answering and attaching are one act here, and only on a call nobody has answered yet.** A
    /// takeover negotiated in the `200` is the whole of the caller's media path from the first packet, so
    /// `received_from`, the canceller, the detector and the wire rate are all properties of the answer
    /// and come from the profile named here. A call the flow has already answered and anchored takes
    /// [`Self::attach_bot`] instead; see there for what that costs.
    ///
    /// `caller` and `bot.media` pick the media profile: `caller` the way an anchored prompt's does (one of
    /// the organisation's own phones takes the source hint, a carrier does not), `bot.media` by the bot's own
    /// setting of who owns turn taking (`siphon_pbx_core::voice_bot_media`). `bot.audio` goes beside it as
    /// `media_flags`, holding only what the bot changes, and is left off entirely when it changes nothing.
    fn answer_with_bot(&self, caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_>;
    /// Give the bot at `ws_uri` the audio of a call the flow has **already** answered and anchored at the
    /// media engine, or move a bot already on the line to a different server.
    ///
    /// One verb for both, because the engine decides which it is from what the call already holds and
    /// there is nothing for a controller to say about it (`attach_ws_bridge`, siphon-rtp 0.10.0): a call
    /// with a bridge has that bridge re-pointed, carrying its codec, wire rate, uplink processing, source
    /// gate, SRTP keying and any ICE selection across with no renegotiation; a single-leg call on the
    /// engine's own pipeline has its leg taken off that pipeline, keeping its transport and its keys, and
    /// [`Self::detach_bot`] gives it back.
    ///
    /// **The bot gets the same media it would have got by answering, and `caller` is what makes that true.**
    /// `stream_start {mode: "bridge"}` takes a `profile` since siphon-sip 1.12.0, resolved to the named
    /// profile's **answer half** — literally the flags [`Self::answer_with_bot`] hands `answer_local` — and
    /// the engine reads the same four things off it either way: the wire sample rate, noise suppression, the
    /// echo settings and the voice-activity / barge-in configuration
    /// (`WsBridgeProcessing::from_profile`, siphon-rtp 0.11.0, "nothing else in the profile is read"). So the
    /// same profile is named here as there, by the same rule, and a bot behind a greeting holds the same
    /// conversation as one that answered the call.
    ///
    /// Until those releases a runtime attach carried no profile at all, so the wire fell back to the leg's
    /// own PCM rate with noise suppression, echo cancellation, the detector and barge-in all off. That was
    /// measured live rather than inferred — 8 kHz on this path against 16 kHz on the answer's — and it is
    /// what the e2e still asserts, now for the two paths agreeing.
    ///
    /// **One difference does remain, and it is the leg's rather than the bot's.** A call the flow already
    /// answered keeps the ingress source gate its anchor profile set, not the `symmetric` one the voice-bot
    /// profile carries, because the leg was built before the bot was named and the attach does not rebuild
    /// it. That gate is the one the greeting was already heard through, so it is not a new failure mode, and
    /// an unknown profile name is refused before anything is sent rather than silently ignored.
    ///
    /// Refused while a recording, a WebSocket tee, a SIPREC subscription, a DTMF block, echo or an
    /// interception runs on the pipeline (`ws-takeover-anchor-busy`), because handing the leg away would
    /// stop it silently.
    ///
    /// The bot's own audio settings go with the profile, as on [`Self::answer_with_bot`].
    fn attach_bot(&self, caller: CallerOrigin, bot: BotLeg, ws_uri: String) -> VerbFuture<'_>;
    /// Give the bot at `ws_uri` the place of one party of an answered, bridged two-party call, leaving the
    /// other party on the call: `stream_start {mode: "bridge", party}` (siphon-sip 1.31.0, siphon-rtp 1.11.0).
    ///
    /// The takeover a listener asks for. `origin` is where the replaced party came from, which picks the media
    /// profile exactly as it does for [`Self::attach_bot`], so a bot that takes a party over hears the call the
    /// way one that was handed the caller does. The tees and the recording on the call survive it, which is
    /// why nothing is detached first. [`Self::detach_bot`] gives the party back.
    fn take_over_party(
        &self,
        party: siphon_pbx_core::call_join::JoinParty,
        origin: CallerOrigin,
        bot: BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_>;
    /// Put the bot at `ws_uri` into an answered, bridged two-party call without taking either party off it:
    /// `stream_start {mode: "join"}` with `whisper_to` when the bot is to be heard by one party only
    /// (siphon-sip 1.31.0, siphon-rtp 1.12.0). Absent, both parties hear it and it hears both.
    ///
    /// The profile and the bot's own settings go as they do for [`Self::attach_bot`]. [`Self::end_join`] ends
    /// it, with no re-INVITE.
    fn join_bot(
        &self,
        whisper_to: Option<siphon_pbx_core::call_join::JoinParty>,
        origin: CallerOrigin,
        bot: BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_>;
    /// End a join or a whisper: `stream_stop {mode: "join"}`. The call goes on between its two parties and
    /// every tee and recording on it is untouched.
    fn end_join(&self) -> VerbFuture<'_>;
    /// Loop `source` to one party only, until [`Self::release_party`]: `play {repeat: "inf", party}`. What the
    /// party a take-over leaves behind hears. Refused by the engine for the party a bot holds, because it
    /// would cut the bot.
    fn hold_party(
        &self,
        party: siphon_pbx_core::call_join::JoinParty,
        source: HoldSource,
    ) -> VerbFuture<'_>;
    /// Stop what is playing to one party only: `stop {party}`.
    fn release_party(&self, party: siphon_pbx_core::call_join::JoinParty) -> VerbFuture<'_>;
    /// Decline the REFER a phone is waiting on, with this final response.
    ///
    /// A transfer a phone asks for reaches siphon-pbx as a pending REFER that siphon-sip holds
    /// un-answered; it is this verb or [`Self::accept_refer_to_aor`] /
    /// [`Self::accept_refer_out`] **or nothing**, because a controller that answers none of them has
    /// the REFER declined `603 Decline` for it when the decision deadline expires — three seconds of
    /// silence on the phone and not a word in our own log about a transfer having been asked for.
    /// Which is what every transfer from every phone used to get. See [`crate::transfer`] for the
    /// decision these carry out.
    ///
    /// `reason` rides the status line, and it is deliberately not siphon-sip's own `"Decline"`: the two
    /// are otherwise the same response, so a distinct phrase is the only thing on the wire that
    /// distinguishes a decision from a deadline.
    ///
    /// Refused `not_found` when no REFER is pending — already decided, already timed out, or the call
    /// is gone. That is not an error to act on: the phone has its answer either way, and the one thing
    /// a late second answer must not do is put a second final response on a transaction that is over.
    fn reject_refer(&self, code: u16, reason: &'static str) -> VerbFuture<'_>;
    /// Accept the pending REFER **for this application to carry out**: siphon-sip answers `202`, sends the
    /// first sipfrag `NOTIFY` (`100 Trying`) and dials nothing. The parties are then moved with the other
    /// verbs and the referrer told how it went with [`Self::complete_refer`], within `timeout_secs` (at most
    /// 180), past which siphon-sip reports `503` to the referrer itself and says so with a `TransferTimedOut`
    /// event ([`crate::actor::CallInput::ReferTimedOut`]).
    ///
    /// This is the one way to carry out a transfer for a pair of calls this application bridged, which
    /// siphon-sip's own terminated transfer does not move (it re-pairs the legs of the call the REFER arrived
    /// on). Refused `not_found` when no REFER is pending any more.
    fn accept_refer_controller(&self, timeout_secs: u32) -> VerbFuture<'_>;
    /// Report how a transfer accepted with [`Self::accept_refer_controller`] went: the referrer's subscription
    /// ends with a sipfrag of `code` (a 2xx for a transfer that succeeded) and `reason`.
    ///
    /// **Before the referrer's leg is released**: the `NOTIFY` travels on its dialog, so afterwards this is
    /// refused `not_found`. Refused `invalid_state` when no such transfer is open (already reported, past its
    /// deadline, or its referrer hung up).
    fn complete_refer(&self, code: u16, reason: &'static str) -> VerbFuture<'_>;
    /// Break this call's bridge to another call this application owns. Both legs stay answered and owned,
    /// held; a later [`Self::bridge`] joins them again. Refused `invalid_state` when the call is not bridged.
    fn unbridge(&self) -> VerbFuture<'_>;
    /// Send a REFER on the caller's own leg, asking the caller's side to place the call to `to` itself:
    /// a voice bot's transfer in `refer` mode.
    ///
    /// **The reply is only that the REFER was sent.** RFC 3515 §2.4.4 puts the outcome on the REFER's
    /// implicit subscription, as a `message/sipfrag` NOTIFY, so it arrives later as an event:
    /// [`crate::actor::CallInput::ReferSettled`], from siphon-sip's `TransferCompleted` or
    /// `TransferFailed`, of which exactly one follows each REFER. A `2xx` to the REFER itself is the far
    /// side taking it on for processing and nothing more, which is why siphon-sip reports it as progress
    /// rather than as a completion (`TransferStage::Accepted`, 1.15.x) and why nothing here reads it.
    ///
    /// `not_found` for a call that is gone, `bad_request` for a `to` that is not a SIP URI.
    fn refer(&self, to: String) -> VerbFuture<'_>;
    /// Carry out the transfer a phone asked for: ring every phone registered at `aor` and hand the
    /// call's **other** party to whichever answers.
    ///
    /// siphon-sip answers the REFER `202`, dials the address-of-record over the flow its phone
    /// registered on and through the Path its binding carries, keeps the first contact to answer and
    /// CANCELs the rest, re-anchors it with the surviving party, releases the referrer's leg and
    /// reports the whole outcome to the referrer on the REFER's own subscription. Which party survives
    /// is siphon-sip's to work out, not ours: it knows which leg the REFER arrived on.
    ///
    /// **The address-of-record form is what makes this reach a desk phone at all.** Every phone in this
    /// deployment registers over TLS through a proxy and is reachable only on the connection it holds
    /// open, which no address can name — so a transfer target given as a plain URI reaches nothing. The
    /// `{aor}` target arrived in siphon-sip 1.13.0; before it, this verb could not serve an internal
    /// transfer at all, which is why none was shipped rather than one that would pass CI and fail in
    /// the office.
    ///
    /// `presented` is who the rung phone is shown as calling, for the reason a ring names one
    /// ([`PresentedCaller`]): the party being handed over, at the organisation's own SIP domain, so the
    /// phone shows and keeps a number that means something when it is called back.
    ///
    /// `browser_only` is whether every contact registered under `aor` is a browser's
    /// ([`RingTarget::registered_here`]): the new leg is then offered what a browser takes (DTLS-SRTP and
    /// ICE), exactly as a ring to it is, because a desk phone's plain RTP leaves a browser unable to answer.
    ///
    /// Refused `not_found` when nobody is registered at `aor` — the extension exists and its phone is
    /// switched off — which reaches this crate as [`VerbError::TargetNotFound`] and is answered to the
    /// phone rather than left to the deadline. Also `not_found` when no REFER is pending any more.
    fn accept_refer_to_aor(
        &self,
        aor: String,
        presented: Option<PresentedCaller>,
        survivor: CallerOrigin,
        browser_only: bool,
        via: TransferVia,
    ) -> VerbFuture<'_>;
    /// Carry out the transfer a phone asked for to an extension whose phones are registered **only on
    /// another node**: the new leg goes to that node's siphon-sip as a `{uri}` target with the signed hop
    /// header, exactly as a ring reaches it ([`NodeLeg`]), and the receiving node rings its own binding with
    /// the profile that binding needs (a browser's or a phone's).
    ///
    /// **Why [`Self::accept_refer_to_aor`] cannot serve it.** An `{aor}` target is resolved against the
    /// registrar of the node siphon-sip runs on, and every node's registrar is its own, so an address that
    /// is registered elsewhere resolves to nothing there and the transfer is refused `not_found`.
    ///
    /// `presented` and `survivor` are what they are for [`Self::accept_refer_to_aor`]; the media profile is
    /// the hop leg's, picked by `survivor` as a ring's is.
    fn accept_refer_to_node(
        &self,
        leg: NodeLeg,
        presented: Option<PresentedCaller>,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_>;
    /// Carry out the transfer a phone asked for by placing the call out through `leg`, and hand the
    /// call's other party to it.
    ///
    /// The same verb as [`Self::accept_refer_to_aor`] with a trunk's leg in place of a phone's: the
    /// request URI, the next hop, the `From`, the asserted identity and the headers are all the ones
    /// [`Self::dial_out`] would have used, because they were built by the same code from the same
    /// routing decision — the organisation's own outbound flow. Nothing about where this call goes or
    /// what it shows is left to siphon-sip, which without them would build the new leg from the
    /// referring phone's own INVITE and present that phone's extension to the carrier.
    ///
    /// `survivor` (here and on [`Self::accept_refer_to_aor`]) is where the party that **stays** came from, and
    /// it picks the media profile exactly as it does for a call out: the pairing the transfer creates has that party on one side and the
    /// carrier on the other, and one of our own phones signals a LAN address it never sends from.
    ///
    /// One leg, not a hunt: the control plane's transfer takes a single target, so a flow naming
    /// several trunks is tried at the first that resolves. The caller says so in its log.
    fn accept_refer_out(
        &self,
        leg: OutboundLeg,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_>;
    /// Carry out the transfer a phone asked for to an extension bound to a Microsoft Teams user: the new
    /// leg goes to the Teams user through Microsoft's first proxy, as a ring of several people reaches one
    /// (see [`TeamsLeg`]), with the organisation's derived trunk as the Contact host Microsoft finds the
    /// customer tenant by, the leg's own identity ([`TeamsLeg::identity`]) and the Teams media profile picked
    /// by where the party that stays came from. The extension's registrar address has no contact for it,
    /// which is why [`Self::accept_refer_to_aor`] cannot serve it.
    fn accept_refer_to_teams(
        &self,
        leg: TeamsLeg,
        survivor: CallerOrigin,
        via: TransferVia,
    ) -> VerbFuture<'_>;
    /// Accept the REFER a phone is waiting on **without placing anything**, to carry the transfer out
    /// elsewhere and report on it (`accept_refer` in `controller` mode): siphon-sip answers `202`, sends the
    /// referrer the first NOTIFY (`100 Trying`) and waits up to `timeout_secs` for [`Self::complete_refer`].
    /// Past it siphon-sip reports `503` to the referrer itself.
    ///
    /// What a node does for a phone it rang for another node's call, whose transfer the owning node judges
    /// and places: this buys the time that takes, past siphon-sip's three-second decision deadline.
    fn accept_refer_to_report_later(&self, timeout_secs: u32) -> VerbFuture<'_>;
    /// Report how a REFER accepted with [`Self::accept_refer_to_report_later`] went: the NOTIFY that ends the
    /// referrer's subscription, `code` being the status in its sipfrag (a `2xx` for a transfer that
    /// happened). Refused `not_found` once the referrer's leg is gone, so the report goes **before** the leg
    /// is released.
    fn complete_refer(&self, code: u16, reason: String) -> VerbFuture<'_>;
    /// Take the bot off the call and put the caller back on the media engine's own pipeline, so prompts,
    /// keypresses, recording and a dial work on it again.
    ///
    /// The anchor the caller lands on is the one `answer_local` builds without a bot, so nothing about it
    /// is a special case downstream: an SDES-SRTP leg's key material moves with the leg and its SRTP
    /// context carries on, a DTLS leg keeps its association and an ICE leg its agent and selected pair,
    /// so the phone sees neither a new handshake nor a new path (`detach_ws_bridge` →
    /// `return_takeover_to_anchor`, siphon-rtp 0.10.0).
    ///
    /// **Its failure is the call's problem and is never smoothed over.** A detach that did not happen
    /// leaves the bot holding the audio, so whatever the flow does next is played to nobody; siphon-sip
    /// surfaces the engine's refusal rather than answering `ok` for the same reason. Only issued on a
    /// call that has a bot, so the engine's idempotent no-bridge case is not something a flow relies on.
    fn detach_bot(&self) -> VerbFuture<'_>;
    /// Stream a **copy** of this call's audio to the service at `ws_uri`: both parties, as two
    /// interleaved channels, for a transcript.
    ///
    /// A copy and nothing else. The call relays on untouched — nothing is re-keyed, nothing renegotiates,
    /// and a tee that cannot keep up drops frames rather than holding the call up (`ws_tee_ended` carries
    /// the count). So this never changes what either party hears, which is what lets a record of a call
    /// be taken without becoming part of it.
    ///
    /// **Both channels, because attribution is structural.** `channels: 2` interleaves the two parties
    /// instead of mixing them, so which of them said something comes from the channel the samples arrived
    /// on rather than from a model's guess — channel 0 the caller, channel 1 the callee
    /// ([`siphon_pbx_core::ai::transcript::Speaker`]). Mixing them to mono would be cheaper on the wire
    /// and would make every segment's speaker a guess.
    ///
    /// **Two consequences of the engine's framing that shape everything above this.** A stereo frame is
    /// emitted only when *both* legs have a full frame buffered, and no comfort silence is ever sent
    /// (siphon-rtp 0.11.0, `crates/siphon-rtp-media/src/bridge/tee.rs`): a call with one party is
    /// therefore not a quieter stereo stream but **caller-only mono**, which the engine degrades to by
    /// itself. And nothing is sent before the two parties are joined. So a tee on the anchored leg carries
    /// the caller alone, and the conversation is only ever teed by the tee that is running *after* the
    /// bridge. See [`Self::attach_tee`]'s caller for why that means re-issuing it.
    ///
    /// No `profile`: siphon-sip refuses it on a tee outright, as it belongs to a takeover, which negotiates
    /// its own wire shape. `shape` carries the rest, and a `sample_rate` of `None` is left to be the
    /// call's own (what a transcript wants: upsampling a narrowband telephone call puts no information into
    /// it that a recogniser can use). Whatever the engine settles on is announced in the socket's own `start` frame and in
    /// `ws_tee_started`, so nothing downstream has to assume it.
    ///
    /// **Issued only when this call has no tee.** The engine documents attaching twice as a replace, but
    /// at 0.11.0 the replace detaches *after* the new sinks are attached and both carry the same
    /// `tee-<call-id>` tag, so the teardown removes the sinks that were just installed and the new socket
    /// gets its `start` frame and then silence. Nothing here relies on that path: the caller detaches
    /// first whenever it believes a tee is attached.
    ///
    /// **`stream_id` names the copy**, so a call can carry a transcript's and a listener's together (up to four
    /// tees, siphon-sip 1.25.1 and siphon-rtp 1.9.0): starting a name that is already running re-points only that
    /// tee, and [`Self::detach_tee`] stops only the one it names. A fifth is refused (`ws-tee-limit`).
    ///
    /// Refused while a bot holds the call's audio (`ws-takeover-call-is-held`), while a pcap capture or a
    /// DTMF block holds the relay forward-only, and on a call pinned to opaque relay for a fax
    /// (`fax-passthrough-needs-decoded-audio`).
    fn attach_tee(&self, stream_id: String, ws_uri: String, shape: TeeShape) -> VerbFuture<'_>;
    /// Stop streaming the copy named `stream_id`, leaving the call itself and any other copy untouched.
    ///
    /// Idempotent in the engine, but only issued on a call this side believes has a tee — for the same
    /// reason [`Self::detach_bot`] is: a verb whose no-op case a flow relies on is a verb whose failure
    /// nobody notices.
    fn detach_tee(&self, stream_id: String) -> VerbFuture<'_>;
    /// Hand both parties of this answered two-party call to the translator at `ws_uri`: `stream_start` with
    /// `mode: split`. The engine streams both legs to one duplex stereo socket (channel 0 the offerer,
    /// channel 1 the answerer) and **isolates the parties from each other**, so each hears only what the
    /// translator sends for them. `sample_rate` is the translator's own, one of the four the engine takes.
    ///
    /// Refused on a call nothing has answered, on one a bot or an announcement answered
    /// (`ws-split-answer-local`), while a bridge or another split holds the call, and on one already in a
    /// split. **A split that ends for any reason but `detached` or `call_deleted` leaves the call silent**
    /// until [`Self::detach_split`] is sent, which is why the actor sends it at once on such an end.
    fn attach_split(&self, ws_uri: String, sample_rate: u32) -> VerbFuture<'_>;
    /// Take the split off and let the parties hear each other again: `stream_stop` with `mode: split`.
    /// Idempotent in the engine. Also what lifts the isolation a failed translator left behind.
    fn detach_split(&self) -> VerbFuture<'_>;
    /// Hand a call an S-CSCF handed over back to it unchanged, through the Route it arrived with, and let
    /// go of it: siphon-sip places the one leg and owns the call from there, and this process is told so by
    /// the call's end (`StasisEnd` with `routed`).
    ///
    /// What a call becomes when this PBX has nothing to do with it on ISC — a served user no organisation
    /// has bound, under the `continue` setting, or an originating call to a number nothing here claims for
    /// an organisation with no outbound flow. The session goes on as if this server were not in its path,
    /// which is what an S-CSCF's own default handling would have done had the server not answered at all,
    /// without the wait. The control plane's `route` verb.
    fn continue_session(&self, onward: ImsLeg) -> VerbFuture<'_>;
}

/// One target of a ring: a phone registered at this PBX, an extension's IMS line, or an extension's
/// Microsoft Teams user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingTarget {
    /// The address-of-record a phone of the organisation registered here under.
    Aor(String),
    /// The address-of-record an extension's browsers registered here under, **every contact of which is a
    /// WebSocket one**. Rung exactly as [`Self::Aor`] is, and told apart only so the dial names the media a
    /// browser takes (ICE-lite, DTLS-SRTP, Opus) for this target. An extension with a browser and a desk
    /// phone both registered is [`Self::Aor`], and its browser is offered what the phone is: siphon-sip
    /// applies one media profile to every contact of an address-of-record, so a ring cannot offer each
    /// contact what it takes.
    Browser(String),
    /// An IMS public identity, rung back through the S-CSCF that handed the call over.
    Ims(ImsLeg),
    /// A Microsoft Teams user, rung through Microsoft's SIP proxy.
    Teams(TeamsLeg),
    /// A phone registered on another siphon-pbx node, rung through that node's siphon-sip with a signed hop.
    Node(NodeLeg),
    /// An Arnacon app, `sip:<identity>@<app listener domain>`: siphon-sip's app listener takes the INVITE,
    /// wakes the app and rings it over its data channel. Rung beside the extension's phones, never instead.
    App(String),
}

impl RingTarget {
    /// The target for an address-of-record registered on **this** node, by whether every live contact
    /// under it is a browser's. The one place that decides it, so a ring this node starts for its own call
    /// and one it serves for another node's hop offer a browser the same media.
    pub fn registered_here(aor: String, browser_only: bool) -> Self {
        if browser_only {
            Self::Browser(aor)
        } else {
            Self::Aor(aor)
        }
    }

    /// What the control plane will name the branch by: the address-of-record for a registered phone, and
    /// the Request-URI for an IMS line or a Teams user (through the first of Microsoft's proxies). How an
    /// answering branch is traced back to the extension it rang.
    pub fn key(&self) -> &str {
        match self {
            Self::Aor(aor) | Self::Browser(aor) => aor,
            Self::Ims(leg) => &leg.uri,
            Self::Teams(leg) => &leg.first_hop().uri,
            Self::Node(leg) => &leg.uri,
            Self::App(uri) => uri,
        }
    }

    /// Every name the control plane may report a branch of this target by: [`Self::key`], and for a Teams
    /// user the Request-URI through each of the proxies after the first as well, since a branch that failed
    /// over is named by the proxy it went through.
    pub fn keys(&self) -> Vec<&str> {
        match self {
            Self::Teams(leg) => std::iter::once(&leg.first)
                .chain(&leg.hops)
                .map(|hop| hop.uri.as_str())
                .collect(),
            Self::Aor(_) | Self::Browser(_) | Self::Ims(_) | Self::Node(_) | Self::App(_) => {
                vec![self.key()]
            }
        }
    }
}

/// A phone registered on another siphon-pbx node, and how to ring it from this one.
///
/// **Every node's registrar is its own**, so a phone that registered on node B is reachable through node B's
/// siphon-sip alone, over the connection it registered on. This node therefore sends that leg to node B's
/// siphon-sip as an ordinary `{uri}` target — over TCP to B's cluster address — carrying a signed hop
/// header that tells B's controller which phone to ring (`siphon_pbx_core::cluster_hop`). B rings it from
/// its own registrar and relays the outcome back on this leg, so to this call it is one more branch of its
/// dial: forked beside local phones, CANCELled when another answers, reported by its Request-URI.
///
/// The media goes through both engines: this node's anchors the caller, B's anchors the phone, and the two
/// are joined by plain RTP between the nodes. See `live.rs`'s `node_target` for the profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeLeg {
    /// The address-of-record as the other node's registrar keyed it.
    pub aor: String,
    /// The node that holds the registration.
    pub node: String,
    /// The Request-URI: the AoR with an `x-siphon-node` parameter naming the node, so a branch to a phone
    /// on another node is never confused with one to the same AoR registered here, which a dial reports by
    /// the same name otherwise.
    pub uri: String,
    /// `sip:<that node's cluster address>:5060;transport=tcp`: where the INVITE actually goes.
    pub next_hop: String,
    /// The signed `X-Siphon-Cluster` header value.
    pub hop: String,
    /// This node's own cluster address, presented as the host of its Contact on the leg, so the other node
    /// sends its in-dialog requests where this node is reachable from it rather than to the address phones
    /// and carriers reach.
    pub contact_host: String,
}

impl NodeLeg {
    /// The phone at `aor` on `node`, reached at `peer` (that node's cluster address), with `hop` signed for
    /// it, presenting `own` (this node's cluster address) as its Contact host.
    pub fn new(
        aor: &str,
        node: &str,
        peer: std::net::IpAddr,
        own: std::net::IpAddr,
        hop: String,
    ) -> Self {
        Self {
            aor: aor.to_owned(),
            node: node.to_owned(),
            uri: format!("{aor};x-siphon-node={node}"),
            next_hop: cluster_next_hop(peer),
            hop,
            contact_host: own.to_string(),
        }
    }
}

/// Where a leg to another siphon-pbx node's siphon-sip goes: TCP to port 5060 of its cluster address.
pub fn cluster_next_hop(peer: std::net::IpAddr) -> String {
    let host = match peer {
        std::net::IpAddr::V6(v6) => format!("[{v6}]"),
        std::net::IpAddr::V4(v4) => v4.to_string(),
    };
    format!("sip:{host}:5060;transport=tcp")
}

/// One Microsoft Teams user to ring: their number, the ways to them through Microsoft's proxies in the order
/// Direct Routing names them, the Contact host Microsoft finds the organisation by, and who the Teams user is
/// shown as calling.
///
/// **Every proxy, and a ring that does not ring the same person twice.** Direct Routing names three proxies,
/// `sip`, `sip2` and `sip3.pstnhub.microsoft.com`. A ring of this Teams user alone hunts down them in order,
/// each target with `reroute_after_progress: false` (siphon-sip 1.15.1): a proxy that never rang the user
/// (refused the connection, failed before any `101`-`199`, or a `503` with `Retry-After`) moves the dial on to
/// the next, while one that rang them ends the dial on whatever comes next, a busy or a ring timeout
/// included. Without that flag a sequential dial moves on whenever a target ends unanswered, which rings the
/// person again through the next proxy after they did not pick up.
///
/// **A parallel ring takes the first proxy alone.** A ring of several people at once is a parallel dial, and
/// a parallel dial cannot nest a sequence per target, so each Teams user in it is rung through the first
/// proxy only. `sip.pstnhub.microsoft.com` routes to Microsoft's nearest healthy region and redirects on a
/// regional failure, so that is still failover, only Microsoft's rather than ours. See `live.rs`'s
/// `ring_arguments`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsLeg {
    number: String,
    first: TeamsHop,
    hops: Vec<TeamsHop>,
    contact_host: String,
    presented: Option<PresentedCaller>,
    verify_server: bool,
    caller_withheld: bool,
}

/// The way to a Teams user through one of Microsoft's proxies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsHop {
    /// `sip:<number>@<proxy host>;user=phone`: a telephone number, at the proxy, which is the Request-URI
    /// Microsoft's Direct Routing interface takes.
    pub uri: String,
    /// `sip:<proxy host>:<port>;transport=tls`: where the INVITE actually goes.
    pub next_hop: String,
}

impl TeamsHop {
    fn new(number: &str, proxy_host: &str, proxy_port: u16) -> Self {
        Self {
            uri: format!("sip:{number}@{proxy_host};user=phone"),
            next_hop: format!("sip:{proxy_host}:{proxy_port};transport=tls"),
        }
    }
}

impl TeamsLeg {
    /// The Teams user `number` (E.164, with `;ext=` on a shared main number) of the organisation whose derived-trunk FQDN is `contact_host`,
    /// through `proxies`, `(host, port)` in the order they are tried. `None` when no proxy is named, since a
    /// Teams user cannot be reached through none.
    ///
    /// `presented` is who the Teams user sees calling; see [`PresentedCaller`]. For Teams it is named at the
    /// organisation's derived-trunk FQDN rather than its SIP domain, which Microsoft knows nothing about.
    ///
    /// `verify_server` is whether siphon-sip checks the proxy's certificate on a connection it opens for the
    /// leg: the deployment's choice, made with the authority Microsoft's certificates chain to (see
    /// [`siphon_pbx_core::config::TeamsConfig::server_ca`]).
    pub fn new(
        number: &str,
        proxies: &[(String, u16)],
        contact_host: &str,
        presented: Option<PresentedCaller>,
        verify_server: bool,
    ) -> Option<Self> {
        let mut hops = proxies
            .iter()
            .map(|(host, port)| TeamsHop::new(number, host, *port));
        let first = hops.next()?;
        Some(Self {
            number: number.to_owned(),
            first,
            hops: hops.collect(),
            contact_host: contact_host.to_owned(),
            presented,
            verify_server,
            caller_withheld: false,
        })
    }

    /// The caller asked to be withheld: the leg is anonymous in From and carries `Privacy: id`, while the
    /// real number stays in `P-Asserted-Identity`, which is how Direct Routing takes an anonymous call.
    #[must_use]
    pub fn withholding_the_caller(mut self, withheld: bool) -> Self {
        self.caller_withheld = withheld;
        self
    }

    /// Whether the caller asked to be withheld.
    pub fn caller_withheld(&self) -> bool {
        self.caller_withheld
    }

    /// The Teams user's number, E.164, with `;ext=` on a shared main number.
    pub fn number(&self) -> &str {
        &self.number
    }

    /// The way to the Teams user through the first proxy: the one a parallel ring uses.
    pub fn first_hop(&self) -> &TeamsHop {
        &self.first
    }

    /// Every way to the Teams user, the first proxy first: the hunt a ring of this user alone makes.
    pub fn hops(&self) -> Vec<&TeamsHop> {
        std::iter::once(&self.first).chain(&self.hops).collect()
    }

    /// The host this PBX presents in its Contact on the leg: `<label>.<base>`, the organisation's derived
    /// trunk, which is how Microsoft finds the customer tenant the call is for.
    pub fn contact_host(&self) -> &str {
        &self.contact_host
    }

    /// Who the Teams user sees calling.
    pub fn presented(&self) -> Option<&PresentedCaller> {
        self.presented.as_ref()
    }

    /// Whether siphon-sip verifies the proxy's certificate on the leg's connection.
    pub fn verify_server(&self) -> bool {
        self.verify_server
    }

    /// Who the leg presents to Microsoft, whichever verb places it: a ring's dial target, a transfer's new
    /// leg, a placed call's or a consult's originate. The caller in `From` and asserted in
    /// `P-Asserted-Identity` with the same URI (the carrier trunk is created with `-ForwardPAI $true`); a
    /// withheld caller anonymous in `From`, the real number kept in `P-Asserted-Identity`, and `Privacy: id`
    /// (RFC 3323, RFC 3325 §9.3), which is how Direct Routing takes an anonymous call.
    pub fn identity(&self) -> TeamsIdentity {
        let mut identity = TeamsIdentity::default();
        if let Some(caller) = self.presented() {
            identity.from = Some(caller.uri.clone());
            identity.from_display = Some(caller.display.clone());
            identity.p_asserted_identity = Some(caller.uri.clone());
        }
        if self.caller_withheld {
            let anonymous = PresentedCaller::withheld();
            identity.from = Some(anonymous.uri);
            identity.from_display = Some(anonymous.display);
            identity.headers = vec![("Privacy".to_owned(), "id".to_owned())];
        }
        identity
    }
}

/// What a leg toward a Teams user presents: see [`TeamsLeg::identity`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamsIdentity {
    pub from: Option<String>,
    pub from_display: Option<String>,
    pub p_asserted_identity: Option<String>,
    pub headers: Vec<(String, String)>,
}

/// A caller that came in through Microsoft Teams Direct Routing: what this PBX presents back to it.
///
/// Microsoft finds the customer tenant a dialog belongs to by the host of the SBC's Contact, so every
/// Contact the caller is shown — the 18x and 2xx this PBX answers it with, and the ones a dial relays to it —
/// has to name the organisation's derived trunk, `<label>.<base>`, rather than the address siphon-sip
/// advertises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsCaller {
    /// `<label>.<base>`.
    pub contact_host: String,
}

/// One leg sent back into an IMS core through the S-CSCF: the request the PBX places as a routing B2BUA
/// (TS 24.229 §5.7.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImsLeg {
    /// The Request-URI: the public identity rung, or the number dialled out.
    pub uri: String,
    /// The route set the leg carries, topmost first: the S-CSCF's own Route entry as it was received,
    /// original dialog identifier and all, which is how the S-CSCF knows which session this continues.
    /// The leg goes to its topmost entry.
    pub route: Vec<String>,
    /// The identity asserted to the S-CSCF (RFC 3325): the caller on a terminating session, the served
    /// user or the company number on an originating one.
    pub p_asserted_identity: Option<String>,
    /// The leg's From: the party's own identity as a SIP URI, so the far phone never sees this server's
    /// host. `None` leaves siphon-sip's own, for a session handed back on `route`, which takes none.
    pub from: Option<String>,
    /// Headers the leg carries besides: the session's charging vector, and `Privacy` for a withheld caller.
    pub headers: Vec<(String, String)>,
}

/// Where the call came from, which decides how its caller's own leg is gated at the relay — whether the
/// flow places a call out ([`CallControl::dial_out`]) or answers it and anchors it
/// ([`CallControl::answer_anchored`]). Settled by the registrar: the only thing that says who is calling
/// is the connection the INVITE arrived on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerOrigin {
    /// The INVITE arrived from the source address of one of the organisation's live registrations, so
    /// the caller is one of its own phones — behind NAT as often as not.
    RegisteredPhone,
    /// As [`Self::RegisteredPhone`], and the registration the INVITE arrived from is a browser's: a WebRTC
    /// client registered over WebSocket. Everything that is true of one of the organisation's own phones is
    /// true of it (who is calling, which organisation it belongs to, whether it may call out) and
    /// [`Self::is_registered`] says so; what differs is only the media its own leg takes, ICE and DTLS-SRTP
    /// with Opus, and a source hint it has no use for because ICE verifies the address.
    RegisteredBrowser,
    /// A browser calling in on a web-call token over WebSocket, **without registering**. Its media is a
    /// browser's (ICE and DTLS-SRTP with Opus, no source hint), which [`Self::is_browser`] says; but it is
    /// not one of the organisation's own clients, so [`Self::is_registered`] is false and nothing that is
    /// reserved for a registered phone (placing a call out, a feature code, a transfer it asks for) is open
    /// to it. The token let it reach the flow it names and nothing else.
    WebCall,
    /// A WhatsApp user calling a business number the organisation has bound, from Meta's networks
    /// (`siphon_pbx_core::whatsapp`). Its media is Meta's: SDES-SRTP with Opus ([`Self::is_whatsapp`] says
    /// so, and the media profile is chosen by it), and the leg faces a siphon-sip gateway group that bars
    /// every re-INVITE toward it. It is not one of the organisation's own clients, so [`Self::is_registered`]
    /// is false and nothing reserved for a registered phone is open to it.
    WhatsApp,
    /// Anywhere else: a carrier delivering a call, or one that a flow forwards on, most of all.
    Elsewhere,
    /// Another siphon-pbx node of the cluster, relaying a call it took to this one (a phone registered here,
    /// or a trunk this node owns). Everything that is true of [`Self::Elsewhere`] is true of it, except that
    /// its engine is a known peer with no NAT to guess at: its leg takes `asymmetric` (never latches), which
    /// is what the media profile is chosen by (`siphon_pbx_core::siphon_sip::FROM_NODE_TWINS`) and nothing
    /// else.
    ClusterNode,
}

/// Why a leg to an outside line is refused for a WhatsApp call, as it is logged and as a refusal names it.
pub const WHATSAPP_NO_BREAKOUT: &str = "a WhatsApp call may not leave through an outside line";

/// Why a call to a WhatsApp user is refused for a caller that is not one of the organisation's own clients.
pub const WHATSAPP_ONLY_FROM_OWN_CLIENTS: &str =
    "only a phone or browser of the organisation may place a call to a WhatsApp user";

impl CallerOrigin {
    /// Whether the caller's own leg is a WebRTC browser leg: a registered browser, or a web call. What the
    /// media profile is chosen by, and nothing else: it says nothing of what the caller may do.
    pub fn is_browser(self) -> bool {
        matches!(self, Self::RegisteredBrowser | Self::WebCall)
    }

    /// Whether the caller's own leg is Meta's: a WhatsApp user. What the media profile is chosen by, and
    /// nothing else: it says nothing of what the caller may do.
    pub fn is_whatsapp(self) -> bool {
        matches!(self, Self::WhatsApp)
    }

    /// Whether a call from this caller may be bridged to a line outside the organisation: a carrier
    /// trunk, a number a REFER sends the caller's side to (an extension's own IMS line is its user's handset,
    /// not an outside line, and is not asked about). **False for a WhatsApp
    /// caller**, whose call Meta's terms keep off the public telephone network. Asked at the one place a
    /// carrier leg is built (`outbound_leg`) and for a bot's REFER to a number, and it
    /// follows the call's origin, which a transfer does not change.
    pub fn may_leave_through_an_outside_line(self) -> bool {
        !self.is_whatsapp()
    }

    /// Whether a call from this caller may be placed to a WhatsApp user (a dial out to WhatsApp): only the
    /// organisation's own registered clients, a desk phone or a browser, may.
    ///
    /// **False for a call a carrier delivered** (that would be a PSTN call broken out into WhatsApp, which
    /// a business account is not for), **for a WhatsApp caller** (WhatsApp to WhatsApp is no use case), and
    /// for a web call, which is not one of the organisation's own clients. The same question as
    /// [`Self::is_registered`], named for what it decides so a later origin has to be considered here.
    pub fn may_place_a_whatsapp_call(self) -> bool {
        self.is_registered()
    }

    /// Whether the caller is one of the organisation's own registered clients, a desk phone or a browser.
    /// **Every entitlement decision asks this and not `== RegisteredPhone`**: a browser is a registered
    /// client, and a check that named the phone variant alone would quietly refuse it.
    pub fn is_registered(self) -> bool {
        matches!(self, Self::RegisteredPhone | Self::RegisteredBrowser)
    }
}

/// Who a rung phone of the organisation is shown as calling: the caller's own number, at the
/// organisation's own SIP domain.
///
/// **Named rather than left to siphon-sip, because only siphon-pbx knows the domain.** Left alone,
/// siphon-sip presents the caller's `From` with its host replaced by its own advertised address, which
/// hides the caller's side and is all it can do: a desk phone then shows, and keeps in its call log, a
/// number at an IP address. The organisation's domain is the one host at which that number means
/// something to the phone, because a call placed back to it arrives here and takes the outbound flow.
///
/// The display name travels with it explicitly, empty included: siphon-sip drops the caller's display
/// name from a leg that names a `from` unless one is named too, and an empty one presents none.
///
/// A ring names none at all (`None` at the call site) when the caller's number cannot be written into
/// a URI as it stands, an empty one above all. siphon-sip's own presentation is then the better answer
/// than a URI built from a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentedCaller {
    /// `sip:<caller's number>@<the organisation's SIP domain>`.
    pub uri: String,
    /// The caller's display name, empty when it sent none.
    pub display: String,
}

impl PresentedCaller {
    /// The caller of a call that asked to be withheld, as a phone of the organisation is shown it: the
    /// anonymous identity of RFC 3323 §4.1.1.3, never the number the caller sent.
    pub fn withheld() -> Self {
        Self {
            uri: "sip:anonymous@anonymous.invalid".to_owned(),
            display: "Anonymous".to_owned(),
        }
    }

    /// The caller `number`, named `name`, as a phone of the organisation at `domain` is shown it.
    ///
    /// `None` when the number is empty or holds anything beyond what a telephone number or an
    /// extension is written with: this builds a URI by hand, and a user part needing escapes is not
    /// worth guessing at when leaving the field out has a sound meaning of its own.
    pub fn at(number: &str, name: &str, domain: &str) -> Option<Self> {
        let writable = !number.is_empty()
            && number
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+-_.*#".contains(character));
        if !writable || domain.is_empty() {
            return None;
        }
        Some(Self {
            uri: format!("sip:{number}@{domain}"),
            // siphon-sip writes the name between double quotes as it is given, so the two characters
            // that would end or escape that quoting, and anything that would end the header, are left
            // out rather than trusted.
            display: name
                .chars()
                .filter(|character| !matches!(character, '"' | '\\') && !character.is_control())
                .collect(),
        })
    }
}

/// One attempt at placing a call out: the number as the carrier wants it, the trunk to send it to,
/// the identity the branch presents, and the headers it carries (a diverted call's history).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundLeg {
    /// The request URI, which keeps its shape whatever the next hop is.
    pub uri: String,
    /// Where the INVITE actually goes: the trunk's host, port and transport.
    pub next_hop: String,
    /// The `From` user this branch presents: the identity the trunk authenticates as.
    ///
    /// Per branch rather than per call, because the identity a carrier accepts belongs to that
    /// carrier: a hunt down a list of trunks presents a different one on each. Left unset, the
    /// framework puts the caller there — an extension, which a carrier that looks its account up by
    /// the `From` user does not recognise, so it challenges the INVITE and goes on challenging it
    /// however correct the digest is.
    pub from: Option<String>,
    /// The number to show the called party, asserted rather than claimed. A bare SIP URI.
    pub p_asserted_identity: Option<String>,
    /// A withheld caller rides a `Privacy` header here rather than the control plane's typed
    /// `privacy`, which anonymises `From` — and an anonymous `From` is one a carrier keying on that
    /// user does not recognise, which is the whole fault this identity exists to fix.
    pub headers: Vec<(String, String)>,
    /// What this branch's carrier takes for its media, from its own trunk. It decides half of the
    /// media profile the dial names; the caller's origin decides the other half.
    pub carrier_media: siphon_pbx_core::trunks::CarrierMedia,
    /// The node that owns the trunk, when the branch goes there to leave from it rather than to the
    /// carrier (`outbound_via_owner`). [`Self::next_hop`] is then that node's siphon-sip, [`Self::headers`]
    /// carry the signed hop, and [`Self::uri`] still names the carrier, which the owning node sends it on to.
    pub relay: Option<NodeRelay>,
    /// The digest account of the trunk this branch goes through, for siphon-sip to answer that carrier's
    /// 401/407 with, on this branch's own dialog too.
    ///
    /// Named on the leg because two organisations' trunks can share one carrier host and port with
    /// different accounts, and a leg that names none is answered with whichever account siphon-sip finds
    /// for the host. `None` for a trunk that authenticates by source address, and for a leg that goes to
    /// another node's siphon-sip ([`Self::relay`]): that node opens the account itself for the leg it puts
    /// on the carrier, so the password never crosses the cluster hop. Its `Debug` never shows the password.
    pub credentials: Option<siphon_pbx_core::trunks::DigestAccount>,
    /// Set on a leg that goes to a WhatsApp user: it is sent through the static `whatsapp` gateway group
    /// (which is barred, and addresses Meta over TLS) instead of to [`Self::next_hop`], barred per leg as well,
    /// with WhatsApp's own media profile ([`crate::live`]). [`Self::credentials`] is then the business number's
    /// account, which answers Meta's challenge.
    pub whatsapp: bool,
}

impl OutboundLeg {
    /// This leg's account as the control client's typed credentials, for the verbs it builds (an originate, a
    /// transfer). The client's type redacts the password from `Debug` as [`DigestAccount`] does.
    ///
    /// [`DigestAccount`]: siphon_pbx_core::trunks::DigestAccount
    #[must_use]
    pub fn client_credentials(&self) -> Option<siphon_control_client::Credentials> {
        self.credentials.as_ref().map(client_credentials_of)
    }

    /// This leg's account as the object a dial target carries (`credentials`), for the arguments built by
    /// hand. Never logged or echoed: siphon-sip keeps it off every reply, event and record.
    #[must_use]
    pub fn credentials_object(&self) -> Option<serde_json::Value> {
        self.credentials.as_ref().map(|account| {
            let mut object = serde_json::json!({
                "username": account.username,
                "password": account.password,
            });
            if let Some(realm) = &account.realm {
                object["realm"] = serde_json::json!(realm);
            }
            object
        })
    }
}

/// A trunk's digest account as the control client's credentials: its realm limits them to a challenge naming
/// it, none answers any.
#[must_use]
pub fn client_credentials_of(
    account: &siphon_pbx_core::trunks::DigestAccount,
) -> siphon_control_client::Credentials {
    let credentials =
        siphon_control_client::Credentials::new(account.username.clone(), account.password.clone());
    match &account.realm {
        Some(realm) => credentials.realm(realm.clone()),
        None => credentials,
    }
}

/// A branch of a call out sent through the node that owns its trunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeRelay {
    /// The node that owns the trunk.
    pub node: String,
    /// This node's own cluster address, presented as the host of its Contact on the leg, so the owning
    /// node sends its in-dialog requests where this node is reachable from it.
    pub contact_host: String,
}

#[cfg(test)]
mod tests {
    use super::PresentedCaller;

    #[test]
    fn a_caller_is_presented_at_the_organisations_domain_with_its_name() {
        assert_eq!(
            PresentedCaller::at("+15550142", "Test Caller", "office.test"),
            Some(PresentedCaller {
                uri: "sip:+15550142@office.test".to_owned(),
                display: "Test Caller".to_owned(),
            })
        );
        // An extension calling another is the same shape.
        assert_eq!(
            PresentedCaller::at("202", "", "office.test").map(|caller| caller.uri),
            Some("sip:202@office.test".to_owned())
        );
    }

    #[test]
    fn a_number_that_cannot_be_written_into_a_uri_names_nobody() {
        // The control beside these is the test above: the same call with a writable number is named.
        for number in ["", "bob smith", "a@b", "1;x=y", "100%", "<1>"] {
            assert_eq!(
                PresentedCaller::at(number, "Test Caller", "office.test"),
                None,
                "{number:?}"
            );
        }
        assert_eq!(PresentedCaller::at("+15550142", "Test Caller", ""), None);
    }

    #[test]
    fn a_display_name_cannot_close_the_quotes_it_is_written_between() {
        let caller = PresentedCaller::at("+15550142", "A \"B\" \\ C\r\nVia: x", "office.test")
            .expect("the number is writable");
        assert_eq!(caller.display, "A B  CVia: x");
    }
}
