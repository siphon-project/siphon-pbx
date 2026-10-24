//! A voice bot's audio, setting by setting: the media engine's processing on the bot's leg, on top of its
//! [`BotMedia`] preset.
//!
//! The preset is the first choice and the right one for most bots. Tuning a bot to one line takes the
//! settings themselves: a speech-to-speech bot on a carrier leg that interrupts itself wants
//! `echo_cancellation` off and everything else its preset gives it. So a bot stores, beside its preset, the
//! settings it changes ([`AudioSettings`]), each optional, and an absent one is the preset's.
//!
//! **What reaches the engine.** The hand-over keeps naming the preset's rendered profile
//! ([`crate::siphon_sip::voice_bot_profile_name`]) and adds siphon-sip's per-call `media_flags` holding only
//! the settings the bot changes ([`AudioSettings::media_flags`]); siphon-sip merges them over the profile for
//! that call alone. A bot that changes nothing sends no `media_flags` key at all, so its calls are byte for
//! byte what they were. Rendering a profile per combination instead would cost a siphon-sip restart per
//! combination, which drops every in-memory registration on the node.
//!
//! **The names are the engine's** (`NgFlagsConfig` in siphon-sip, `ProfileFlags` in siphon-rtp-proto), and
//! so are the rules a value is checked against ([`check`]): the ranges siphon-sip enforces when it loads a
//! profile, the rule siphon-rtp refuses a call on (`echo_long_tail` and `echo_residual_suppression` without
//! the canceller they configure), and bounds of our own for the three settings neither checks. A value that
//! would fail the call is refused when it is saved, with the setting named, not on the call it would fail.
//!
//! **The preset's values and the engine's defaults live here**, read at siphon-rtp 0.15.2, so a console can
//! show what a setting is before anyone changes it and the brief can tell the bot what it was given. A test
//! in [`crate::siphon_sip`] holds the presets to the profiles the renderer actually writes.

use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};

use crate::voice_bot_media::BotMedia;

/// The narrowest and widest echo search window the engine accepts, in milliseconds
/// (`siphon_rtp_proto::ECHO_DELAY_SEARCH_MS_MIN` / `_MAX`, 0.15.2).
pub const ECHO_DELAY_SEARCH_MS: (u32, u32) = (16, 1_000);
/// The shortest and longest echo tail the engine accepts, in milliseconds, which is what
/// `echo_delay_search_ms` means once `echo_long_tail` is on (`ECHO_LONG_TAIL_MS_MIN` / `_MAX`, 0.15.2).
/// The same numbers as the window today; kept apart because the engine keeps them apart, and they have
/// moved independently before.
pub const ECHO_LONG_TAIL_MS: (u32, u32) = (16, 1_000);
/// The lowest and highest WebSocket wire rate siphon-sip accepts, in hertz; the rate must also be a
/// multiple of [`WIRE_RATE_STEP`].
pub const WIRE_RATE_HZ: (u32, u32) = (8_000, 48_000);
/// What a wire rate must be a multiple of.
pub const WIRE_RATE_STEP: u32 = 1_000;
/// Our bound on `ws_vad_min_speech_ms`, which neither siphon-sip nor siphon-rtp checks. Zero is the engine's
/// own default (the start edge fires on the first speech frame). The run adds directly to how long a caller
/// talks before the bot hears that they started, so past a second a caller cannot interrupt with a short
/// word at all: that is a broken bot rather than a tuned one.
pub const MIN_SPEECH_MS: (u32, u32) = (0, 1_000);
/// Our bound on `ws_vad_threshold`, which neither checks. It is the mean-square energy of 16-bit samples, so
/// it can never exceed 32768², and a threshold above that never fires: the detector would never hear the
/// caller. Below one, silence is speech.
pub const VAD_THRESHOLD: (i64, i64) = (1, 1_073_741_824);
/// Our bound on `ws_vad_hangover_ms`, which neither checks. Zero ends the caller's turn on the first quiet
/// frame, which the engine handles; past two seconds every turn ends two seconds after the caller stops,
/// which reads to a caller as a line that has died.
pub const HANGOVER_MS: (u32, u32) = (0, 2_000);

/// Which detector the engine's speech detection runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VadEngine {
    /// Anything loud enough is speech.
    Energy,
    /// What sounds like speech is speech.
    Neural,
}

impl VadEngine {
    pub const ALL: [Self; 2] = [Self::Energy, Self::Neural];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Energy => "energy",
            Self::Neural => "neural",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|engine| engine.as_str() == text)
    }
}

/// The group a console shows a setting under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Echo,
    Noise,
    SpeechDetection,
    Wire,
}

/// What kind of value a setting takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `true` or `false`.
    Switch,
    /// A whole number within the setting's bounds.
    Number,
    /// One of the setting's `choices`.
    Choice,
}

/// What a setting does nothing without, so a console can disable it while that is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Requirement {
    /// `echo_cancellation` on.
    EchoCancellation,
    /// The engine's speech detection on: `ws_vad` or `ws_barge_in` (barge-in turns detection on).
    SpeechDetection,
    /// Speech detection on and running the `energy` detector.
    EnergyDetector,
}

/// One of the twelve settings, under the engine's own name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Setting {
    EchoCancellation,
    EchoDelaySearchMs,
    EchoLongTail,
    EchoResidualSuppression,
    NoiseSuppression,
    WsVad,
    WsVadEngine,
    WsVadMinSpeechMs,
    WsVadThreshold,
    WsVadHangoverMs,
    WsBargeIn,
    WsSampleRate,
}

impl Setting {
    /// Every setting, grouped as a console shows them.
    pub const ALL: [Self; 12] = [
        Self::EchoCancellation,
        Self::EchoDelaySearchMs,
        Self::EchoLongTail,
        Self::EchoResidualSuppression,
        Self::NoiseSuppression,
        Self::WsVad,
        Self::WsVadEngine,
        Self::WsVadMinSpeechMs,
        Self::WsVadThreshold,
        Self::WsVadHangoverMs,
        Self::WsBargeIn,
        Self::WsSampleRate,
    ];

    /// The engine's name for it, which is the key stored, sent and read.
    pub fn name(self) -> &'static str {
        match self {
            Self::EchoCancellation => "echo_cancellation",
            Self::EchoDelaySearchMs => "echo_delay_search_ms",
            Self::EchoLongTail => "echo_long_tail",
            Self::EchoResidualSuppression => "echo_residual_suppression",
            Self::NoiseSuppression => "noise_suppression",
            Self::WsVad => "ws_vad",
            Self::WsVadEngine => "ws_vad_engine",
            Self::WsVadMinSpeechMs => "ws_vad_min_speech_ms",
            Self::WsVadThreshold => "ws_vad_threshold",
            Self::WsVadHangoverMs => "ws_vad_hangover_ms",
            Self::WsBargeIn => "ws_barge_in",
            Self::WsSampleRate => "ws_sample_rate",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|setting| setting.name() == name)
    }

    pub fn group(self) -> Group {
        match self {
            Self::EchoCancellation
            | Self::EchoDelaySearchMs
            | Self::EchoLongTail
            | Self::EchoResidualSuppression => Group::Echo,
            Self::NoiseSuppression => Group::Noise,
            Self::WsVad
            | Self::WsVadEngine
            | Self::WsVadMinSpeechMs
            | Self::WsVadThreshold
            | Self::WsVadHangoverMs
            | Self::WsBargeIn => Group::SpeechDetection,
            Self::WsSampleRate => Group::Wire,
        }
    }

    pub fn kind(self) -> Kind {
        match self {
            Self::EchoCancellation
            | Self::EchoLongTail
            | Self::EchoResidualSuppression
            | Self::NoiseSuppression
            | Self::WsVad
            | Self::WsBargeIn => Kind::Switch,
            Self::WsVadEngine => Kind::Choice,
            Self::EchoDelaySearchMs
            | Self::WsVadMinSpeechMs
            | Self::WsVadThreshold
            | Self::WsVadHangoverMs
            | Self::WsSampleRate => Kind::Number,
        }
    }

    /// The lowest and highest value a number takes, `None` for the others.
    pub fn bounds(self) -> Option<(i64, i64)> {
        let widen = |(low, high): (u32, u32)| (i64::from(low), i64::from(high));
        match self {
            Self::EchoDelaySearchMs => Some(widen((
                ECHO_DELAY_SEARCH_MS.0.min(ECHO_LONG_TAIL_MS.0),
                ECHO_DELAY_SEARCH_MS.1.max(ECHO_LONG_TAIL_MS.1),
            ))),
            Self::WsVadMinSpeechMs => Some(widen(MIN_SPEECH_MS)),
            Self::WsVadThreshold => Some(VAD_THRESHOLD),
            Self::WsVadHangoverMs => Some(widen(HANGOVER_MS)),
            Self::WsSampleRate => Some(widen(WIRE_RATE_HZ)),
            _ => None,
        }
    }

    /// What a number must be a multiple of, where it must be one.
    pub fn step(self) -> Option<i64> {
        (self == Self::WsSampleRate).then_some(i64::from(WIRE_RATE_STEP))
    }

    pub fn unit(self) -> Option<&'static str> {
        match self {
            Self::EchoDelaySearchMs | Self::WsVadMinSpeechMs | Self::WsVadHangoverMs => Some("ms"),
            Self::WsVadThreshold => Some("mean-square energy"),
            Self::WsSampleRate => Some("Hz"),
            _ => None,
        }
    }

    pub fn requires(self) -> Option<Requirement> {
        match self {
            Self::EchoDelaySearchMs | Self::EchoLongTail | Self::EchoResidualSuppression => {
                Some(Requirement::EchoCancellation)
            }
            Self::WsVadEngine | Self::WsVadMinSpeechMs => Some(Requirement::SpeechDetection),
            Self::WsVadThreshold | Self::WsVadHangoverMs => Some(Requirement::EnergyDetector),
            _ => None,
        }
    }

    /// What the setting takes, in words a refusal and a console print as they stand.
    pub fn allowed(self) -> String {
        match self.kind() {
            Kind::Switch => "true or false".to_owned(),
            Kind::Choice => VadEngine::ALL.map(VadEngine::as_str).join(" or "),
            Kind::Number => {
                let (low, high) = self.bounds().unwrap_or((0, 0));
                let unit = self
                    .unit()
                    .map(|unit| format!(" {unit}"))
                    .unwrap_or_default();
                match self.step() {
                    Some(step) => format!("a multiple of {step} from {low} to {high}{unit}"),
                    None => format!("{low} to {high}{unit}"),
                }
            }
        }
    }

    /// What the setting does, in one line a console prints beside it.
    pub fn describes(self) -> &'static str {
        match self {
            Self::EchoCancellation => {
                "Takes the bot's own voice out of what the caller's line sends back, before the bot hears it."
            }
            Self::EchoDelaySearchMs => {
                "How far back the canceller looks for the returning echo, or with a long tail on, how long a tail it spans. Wider costs memory and a slower first lock."
            }
            Self::EchoLongTail => {
                "Spans the whole echo path with one long filter instead of finding the delay first, for a path that moves. Costs 6 to 11 times the processing."
            }
            Self::EchoResidualSuppression => {
                "Suppresses the echo the canceller leaves behind. Adds 32 ms of delay."
            }
            Self::NoiseSuppression => {
                "Cleans steady background noise off the caller's audio before the bot hears it. Runs only on an 8 or 16 kHz wire."
            }
            Self::WsVad => "Tells the bot when the caller starts and stops speaking.",
            Self::WsVadEngine => {
                "Which detector decides: energy reacts to anything loud, neural to what sounds like speech."
            }
            Self::WsVadMinSpeechMs => {
                "How long the caller must speak before the start event fires, so a cough does not count. Rounded up to whole packets; 60 to 120 ms is the useful range."
            }
            Self::WsVadThreshold => {
                "How loud the caller must be for the energy detector to call it speech. Higher is less sensitive."
            }
            Self::WsVadHangoverMs => {
                "How long the energy detector holds on after the caller goes quiet, before the stop event fires."
            }
            Self::WsBargeIn => {
                "Stops the bot's audio the moment the caller talks over it, with no round trip to the bot. Turns speech detection on."
            }
            Self::WsSampleRate => {
                "The rate of the audio between the media engine and the bot, both ways, whatever the call's codec. Noise suppression and echo cancellation run only at 8000 or 16000."
            }
        }
    }
}

/// Why an audio setting was refused: which one, what it takes, and what was wrong.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the voice bot's audio setting {field} was refused: {reason} (it takes {allowed})")]
pub struct AudioRefusal {
    /// The setting's name, or the key that was sent where it names none.
    pub field: String,
    /// What it takes.
    pub allowed: String,
    /// What was wrong with what was sent.
    pub reason: String,
}

impl AudioRefusal {
    fn of(setting: Setting, reason: impl Into<String>) -> Self {
        Self {
            field: setting.name().to_owned(),
            allowed: setting.allowed(),
            reason: reason.into(),
        }
    }
}

/// The settings a bot changes from its preset, each optional: an absent one is the preset's.
///
/// Also the shape of a preset itself ([`preset`]), where an absent setting is one the rendered profile leaves
/// to the engine. Read only through [`AudioSettings::from_json`], so a key the engine does not name, a `null`
/// or a value of the wrong type is refused by name rather than dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioSettings {
    pub echo_cancellation: Option<bool>,
    pub echo_delay_search_ms: Option<u32>,
    pub echo_long_tail: Option<bool>,
    pub echo_residual_suppression: Option<bool>,
    pub noise_suppression: Option<bool>,
    pub ws_vad: Option<bool>,
    pub ws_vad_engine: Option<VadEngine>,
    pub ws_vad_min_speech_ms: Option<u32>,
    pub ws_vad_threshold: Option<i64>,
    pub ws_vad_hangover_ms: Option<u32>,
    pub ws_barge_in: Option<bool>,
    pub ws_sample_rate: Option<u32>,
}

impl AudioSettings {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        self.entries().is_empty()
    }

    /// The settings it holds, in [`Setting::ALL`]'s order, as the engine takes them.
    pub fn entries(&self) -> Vec<(Setting, Value)> {
        let switch = |value: Option<bool>| value.map(Value::from);
        let number = |value: Option<u32>| value.map(Value::from);
        [
            (Setting::EchoCancellation, switch(self.echo_cancellation)),
            (
                Setting::EchoDelaySearchMs,
                number(self.echo_delay_search_ms),
            ),
            (Setting::EchoLongTail, switch(self.echo_long_tail)),
            (
                Setting::EchoResidualSuppression,
                switch(self.echo_residual_suppression),
            ),
            (Setting::NoiseSuppression, switch(self.noise_suppression)),
            (Setting::WsVad, switch(self.ws_vad)),
            (
                Setting::WsVadEngine,
                self.ws_vad_engine
                    .map(|engine| Value::from(engine.as_str())),
            ),
            (Setting::WsVadMinSpeechMs, number(self.ws_vad_min_speech_ms)),
            (
                Setting::WsVadThreshold,
                self.ws_vad_threshold.map(Value::from),
            ),
            (Setting::WsVadHangoverMs, number(self.ws_vad_hangover_ms)),
            (Setting::WsBargeIn, switch(self.ws_barge_in)),
            (Setting::WsSampleRate, number(self.ws_sample_rate)),
        ]
        .into_iter()
        .filter_map(|(setting, value)| value.map(|value| (setting, value)))
        .collect()
    }

    /// The `media_flags` object siphon-sip takes beside a hand-over's `profile`: exactly the settings held
    /// here, under the engine's names. `None` when nothing is held, so a bot that changes nothing sends no
    /// `media_flags` key at all and its verbs are what they were.
    pub fn media_flags(&self) -> Option<Map<String, Value>> {
        let entries = self.entries();
        (!entries.is_empty()).then(|| {
            entries
                .into_iter()
                .map(|(setting, value)| (setting.name().to_owned(), value))
                .collect()
        })
    }

    /// `self`, with each setting it does not hold taken from `base`.
    pub fn over(self, base: Self) -> Self {
        Self {
            echo_cancellation: self.echo_cancellation.or(base.echo_cancellation),
            echo_delay_search_ms: self.echo_delay_search_ms.or(base.echo_delay_search_ms),
            echo_long_tail: self.echo_long_tail.or(base.echo_long_tail),
            echo_residual_suppression: self
                .echo_residual_suppression
                .or(base.echo_residual_suppression),
            noise_suppression: self.noise_suppression.or(base.noise_suppression),
            ws_vad: self.ws_vad.or(base.ws_vad),
            ws_vad_engine: self.ws_vad_engine.or(base.ws_vad_engine),
            ws_vad_min_speech_ms: self.ws_vad_min_speech_ms.or(base.ws_vad_min_speech_ms),
            ws_vad_threshold: self.ws_vad_threshold.or(base.ws_vad_threshold),
            ws_vad_hangover_ms: self.ws_vad_hangover_ms.or(base.ws_vad_hangover_ms),
            ws_barge_in: self.ws_barge_in.or(base.ws_barge_in),
            ws_sample_rate: self.ws_sample_rate.or(base.ws_sample_rate),
        }
    }

    /// Read settings as they are sent and stored: an object whose every key is one of the twelve, each with a
    /// value of its type. Types only: whether a value is in range is [`check`]'s, because one rule (the echo
    /// window) depends on the other settings and the preset.
    ///
    /// `null` is refused rather than read as absent: a key that is there means the bot changes that setting,
    /// and a typo that quietly meant "the engine's default" would be a setting nobody chose.
    pub fn from_json(value: &Value) -> Result<Self, AudioRefusal> {
        let Some(object) = value.as_object() else {
            return Err(AudioRefusal {
                field: "audio".to_owned(),
                allowed: "an object of settings, each optional".to_owned(),
                reason: "it is not an object".to_owned(),
            });
        };
        let mut settings = Self::default();
        for (key, value) in object {
            let Some(setting) = Setting::named(key) else {
                return Err(AudioRefusal {
                    field: key.clone(),
                    allowed: format!("one of {}", Setting::ALL.map(Setting::name).join(", ")),
                    reason: "it is not one of the media engine's settings".to_owned(),
                });
            };
            if value.is_null() {
                return Err(AudioRefusal::of(
                    setting,
                    "null is not a value: leave the setting out to keep the preset's",
                ));
            }
            let wrong_type =
                || AudioRefusal::of(setting, format!("{value} is not a value it takes"));
            let switch = || value.as_bool().ok_or_else(wrong_type);
            let unsigned = || {
                value
                    .as_u64()
                    .and_then(|number| u32::try_from(number).ok())
                    .ok_or_else(wrong_type)
            };
            match setting {
                Setting::EchoCancellation => settings.echo_cancellation = Some(switch()?),
                Setting::EchoDelaySearchMs => settings.echo_delay_search_ms = Some(unsigned()?),
                Setting::EchoLongTail => settings.echo_long_tail = Some(switch()?),
                Setting::EchoResidualSuppression => {
                    settings.echo_residual_suppression = Some(switch()?);
                }
                Setting::NoiseSuppression => settings.noise_suppression = Some(switch()?),
                Setting::WsVad => settings.ws_vad = Some(switch()?),
                Setting::WsVadEngine => {
                    settings.ws_vad_engine = Some(
                        value
                            .as_str()
                            .and_then(VadEngine::parse)
                            .ok_or_else(wrong_type)?,
                    );
                }
                Setting::WsVadMinSpeechMs => settings.ws_vad_min_speech_ms = Some(unsigned()?),
                Setting::WsVadThreshold => {
                    settings.ws_vad_threshold = Some(value.as_i64().ok_or_else(wrong_type)?);
                }
                Setting::WsVadHangoverMs => settings.ws_vad_hangover_ms = Some(unsigned()?),
                Setting::WsBargeIn => settings.ws_barge_in = Some(switch()?),
                Setting::WsSampleRate => settings.ws_sample_rate = Some(unsigned()?),
            }
        }
        Ok(settings)
    }

    /// The object [`Self::from_json`] reads, which is what is stored.
    pub fn to_json(&self) -> Value {
        Value::Object(self.media_flags().unwrap_or_default())
    }
}

impl Serialize for AudioSettings {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let entries = self.entries();
        let mut map = serializer.serialize_map(Some(entries.len()))?;
        for (setting, value) in &entries {
            map.serialize_entry(setting.name(), value)?;
        }
        map.end()
    }
}

/// A bot's settings as a write asks for them: `None` when the request leaves `audio` out, which keeps what
/// is stored, and the settings read by [`AudioSettings::from_json`] otherwise, where `{}` clears every one.
pub fn requested(value: Option<&Value>) -> Result<Option<AudioSettings>, AudioRefusal> {
    value.map(AudioSettings::from_json).transpose()
}

/// A bot's settings as stored (`audio::text`). Every write checked them, so one that does not read is a row
/// written past this release.
pub(crate) fn from_stored(text: &str) -> crate::error::Result<AudioSettings> {
    let value: Value = crate::error::parse_stored("voice bot audio", text)?;
    AudioSettings::from_json(&value).map_err(|refusal| crate::error::Error::Corrupt {
        what: "voice bot audio",
        reason: refusal.to_string(),
    })
}

/// Every setting as the engine runs it on a bot's leg: the engine's defaults, under the preset, under the
/// bot's own settings. What the brief tells the bot it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EffectiveAudio {
    pub echo_cancellation: bool,
    pub echo_delay_search_ms: u32,
    pub echo_long_tail: bool,
    pub echo_residual_suppression: bool,
    pub noise_suppression: bool,
    pub ws_vad: bool,
    pub ws_vad_engine: VadEngine,
    pub ws_vad_min_speech_ms: u32,
    pub ws_vad_threshold: i64,
    pub ws_vad_hangover_ms: u32,
    pub ws_barge_in: bool,
    /// The wire rate. Absent only where nothing names one, which is the leg's own codec rate; every preset
    /// names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ws_sample_rate: Option<u32>,
}

impl EffectiveAudio {
    /// Whether the engine runs its speech detector: barge-in turns it on as well as `ws_vad`.
    pub fn detects_speech(&self) -> bool {
        self.ws_vad || self.ws_barge_in
    }

    /// One setting's value, as the engine takes it; `null` only for a wire rate nothing names.
    pub fn value_of(&self, setting: Setting) -> Value {
        match setting {
            Setting::EchoCancellation => self.echo_cancellation.into(),
            Setting::EchoDelaySearchMs => self.echo_delay_search_ms.into(),
            Setting::EchoLongTail => self.echo_long_tail.into(),
            Setting::EchoResidualSuppression => self.echo_residual_suppression.into(),
            Setting::NoiseSuppression => self.noise_suppression.into(),
            Setting::WsVad => self.ws_vad.into(),
            Setting::WsVadEngine => self.ws_vad_engine.as_str().into(),
            Setting::WsVadMinSpeechMs => self.ws_vad_min_speech_ms.into(),
            Setting::WsVadThreshold => self.ws_vad_threshold.into(),
            Setting::WsVadHangoverMs => self.ws_vad_hangover_ms.into(),
            Setting::WsBargeIn => self.ws_barge_in.into(),
            Setting::WsSampleRate => self.ws_sample_rate.map_or(Value::Null, Value::from),
        }
    }
}

/// What the engine does with a setting nothing names, read at siphon-rtp 0.15.2: the canceller's 256 ms
/// window (`AEC_DELAY_SEARCH_MILLIS`; its long-tail default `AEC_LONG_TAIL_MILLIS` is 256 too), the energy
/// detector (`WsVadEngine::default`), no leading speech run, its ~1 000 000 threshold and 200 ms hangover
/// (`DEFAULT_WS_VAD_THRESHOLD`, `DEFAULT_WS_VAD_HANGOVER_MS`), every stage off, and the leg's own codec rate.
pub const ENGINE_DEFAULTS: EffectiveAudio = EffectiveAudio {
    echo_cancellation: false,
    echo_delay_search_ms: 256,
    echo_long_tail: false,
    echo_residual_suppression: false,
    noise_suppression: false,
    ws_vad: false,
    ws_vad_engine: VadEngine::Energy,
    ws_vad_min_speech_ms: 0,
    ws_vad_threshold: 1_000_000,
    ws_vad_hangover_ms: 200,
    ws_barge_in: false,
    ws_sample_rate: None,
};

/// What a preset's rendered profile sets, and nothing it leaves to the engine.
///
/// The renderer's own constants are the source (`siphon_sip::voice_bot_media_profile`); a test there holds
/// this to what it writes, so the two cannot come to disagree.
pub fn preset(media: BotMedia) -> AudioSettings {
    // Every preset runs a 16 kHz wire, and turns off what it does not turn on.
    let quiet = AudioSettings {
        echo_cancellation: Some(false),
        noise_suppression: Some(false),
        ws_vad: Some(false),
        ws_barge_in: Some(false),
        ws_sample_rate: Some(crate::siphon_sip::BOT_WIRE_RATE),
        ..AudioSettings::default()
    };
    match media {
        BotMedia::EngineTurns => AudioSettings {
            echo_cancellation: Some(true),
            noise_suppression: Some(true),
            ws_vad: Some(true),
            ws_barge_in: Some(true),
            ws_vad_engine: Some(VadEngine::Neural),
            ws_vad_min_speech_ms: Some(crate::siphon_sip::BOT_MIN_SPEECH_MS),
            ..quiet
        },
        BotMedia::BotTurns => AudioSettings {
            echo_cancellation: Some(true),
            ..quiet
        },
        BotMedia::Raw => quiet,
    }
}

/// Every setting as the engine runs a bot set to `media` with `overrides` of its own.
pub fn effective(media: BotMedia, overrides: &AudioSettings) -> EffectiveAudio {
    let merged = overrides.over(preset(media));
    let defaults = ENGINE_DEFAULTS;
    EffectiveAudio {
        echo_cancellation: merged
            .echo_cancellation
            .unwrap_or(defaults.echo_cancellation),
        echo_delay_search_ms: merged
            .echo_delay_search_ms
            .unwrap_or(defaults.echo_delay_search_ms),
        echo_long_tail: merged.echo_long_tail.unwrap_or(defaults.echo_long_tail),
        echo_residual_suppression: merged
            .echo_residual_suppression
            .unwrap_or(defaults.echo_residual_suppression),
        noise_suppression: merged
            .noise_suppression
            .unwrap_or(defaults.noise_suppression),
        ws_vad: merged.ws_vad.unwrap_or(defaults.ws_vad),
        ws_vad_engine: merged.ws_vad_engine.unwrap_or(defaults.ws_vad_engine),
        ws_vad_min_speech_ms: merged
            .ws_vad_min_speech_ms
            .unwrap_or(defaults.ws_vad_min_speech_ms),
        ws_vad_threshold: merged.ws_vad_threshold.unwrap_or(defaults.ws_vad_threshold),
        ws_vad_hangover_ms: merged
            .ws_vad_hangover_ms
            .unwrap_or(defaults.ws_vad_hangover_ms),
        ws_barge_in: merged.ws_barge_in.unwrap_or(defaults.ws_barge_in),
        ws_sample_rate: merged.ws_sample_rate.or(defaults.ws_sample_rate),
    }
}

/// Check a bot's own settings against the engine's rules, under the preset they sit on.
///
/// The rules, in [`Setting::ALL`]'s order, each refusing the setting it is about:
///
///   * `echo_delay_search_ms` within the search window, or within the tail bounds when `echo_long_tail` is
///     on in the end (siphon-sip at profile load, siphon-rtp per call);
///   * `echo_long_tail` and `echo_residual_suppression` only with the canceller on in the end: siphon-rtp
///     refuses the call otherwise (`echo-posture-without-canceller`);
///   * `ws_vad_min_speech_ms`, `ws_vad_threshold` and `ws_vad_hangover_ms` within our own bounds
///     ([`MIN_SPEECH_MS`], [`VAD_THRESHOLD`], [`HANGOVER_MS`]);
///   * `ws_sample_rate` a multiple of 1000 within 8000-48000 (siphon-sip's `validate_ws_sample_rate`).
///
/// Only what the bot sets is checked: a preset's own values are the renderer's, and siphon-sip loaded them.
pub fn check(media: BotMedia, overrides: &AudioSettings) -> Result<(), AudioRefusal> {
    let running = effective(media, overrides);
    let within = |value: i64, (low, high): (i64, i64)| (low..=high).contains(&value);
    if let Some(delay) = overrides.echo_delay_search_ms {
        let (bounds, meaning) = if running.echo_long_tail {
            (
                ECHO_LONG_TAIL_MS,
                "a tail length, since echo_long_tail is on",
            )
        } else {
            (ECHO_DELAY_SEARCH_MS, "a search window")
        };
        if !(bounds.0..=bounds.1).contains(&delay) {
            return Err(AudioRefusal {
                field: Setting::EchoDelaySearchMs.name().to_owned(),
                allowed: format!("{} to {} ms", bounds.0, bounds.1),
                reason: format!("{delay} ms is out of range for {meaning}"),
            });
        }
    }
    for (setting, on) in [
        (Setting::EchoLongTail, running.echo_long_tail),
        (
            Setting::EchoResidualSuppression,
            running.echo_residual_suppression,
        ),
    ] {
        if on && !running.echo_cancellation {
            return Err(AudioRefusal {
                field: setting.name().to_owned(),
                allowed: "false while echo_cancellation is off".to_owned(),
                reason:
                    "it configures the echo canceller, which is off, and the media engine refuses \
                         the call rather than ignore it"
                        .to_owned(),
            });
        }
    }
    let numbers = [
        (
            Setting::WsVadMinSpeechMs,
            overrides.ws_vad_min_speech_ms.map(i64::from),
        ),
        (Setting::WsVadThreshold, overrides.ws_vad_threshold),
        (
            Setting::WsVadHangoverMs,
            overrides.ws_vad_hangover_ms.map(i64::from),
        ),
        (
            Setting::WsSampleRate,
            overrides.ws_sample_rate.map(i64::from),
        ),
    ];
    for (setting, value) in numbers {
        let (Some(value), Some(bounds)) = (value, setting.bounds()) else {
            continue;
        };
        let stepped = setting.step().is_none_or(|step| value % step == 0);
        if !within(value, bounds) || !stepped {
            return Err(AudioRefusal::of(
                setting,
                format!("{value} is not a value it takes"),
            ));
        }
    }
    Ok(())
}

/// Each preset's value of one setting, as the catalogue lists them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PresetValues {
    pub engine_turns: Value,
    pub bot_turns: Value,
    pub raw: Value,
}

/// One setting as a console offers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingDescription {
    pub setting: Setting,
    pub group: Group,
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    /// What a number must be a multiple of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<i64>,
    /// The values a choice takes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<&'static str>,
    /// What it does nothing without, so a console disables it while that is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires: Option<Requirement>,
    /// What it takes, in words.
    pub allowed: String,
    /// What the engine does with it when nothing names it; `null` for the wire rate, which is then the
    /// leg's own codec rate.
    pub engine_default: Value,
    /// What each preset runs it at.
    pub presets: PresetValues,
    /// [`Setting::describes`].
    pub describes: &'static str,
}

/// Every setting, in the order a console lists them, with what it takes and what each preset runs it at.
pub fn catalogue() -> Vec<SettingDescription> {
    let none = AudioSettings::default();
    let at = |media: BotMedia, setting: Setting| effective(media, &none).value_of(setting);
    Setting::ALL
        .into_iter()
        .map(|setting| SettingDescription {
            setting,
            group: setting.group(),
            kind: setting.kind(),
            minimum: setting.bounds().map(|(low, _)| low),
            maximum: setting.bounds().map(|(_, high)| high),
            step: setting.step(),
            choices: if setting.kind() == Kind::Choice {
                VadEngine::ALL.map(VadEngine::as_str).to_vec()
            } else {
                Vec::new()
            },
            unit: setting.unit(),
            requires: setting.requires(),
            allowed: setting.allowed(),
            engine_default: ENGINE_DEFAULTS.value_of(setting),
            presets: PresetValues {
                engine_turns: at(BotMedia::EngineTurns, setting),
                bot_turns: at(BotMedia::BotTurns, setting),
                raw: at(BotMedia::Raw, setting),
            },
            describes: setting.describes(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(value: Value) -> AudioSettings {
        AudioSettings::from_json(&value).expect("settings")
    }

    fn refused(media: BotMedia, value: Value) -> AudioRefusal {
        let settings = AudioSettings::from_json(&value).expect("well typed");
        check(media, &settings).expect_err("refused")
    }

    #[test]
    fn every_setting_is_named_as_the_engine_names_it_and_reads_back_as_itself() {
        for setting in Setting::ALL {
            assert_eq!(
                serde_json::to_value(setting).expect("serialize"),
                json!(setting.name())
            );
            assert_eq!(Setting::named(setting.name()), Some(setting));
        }
        let all = read(json!({
            "echo_cancellation": false, "echo_delay_search_ms": 512, "echo_long_tail": false,
            "echo_residual_suppression": false, "noise_suppression": true, "ws_vad": true,
            "ws_vad_engine": "energy", "ws_vad_min_speech_ms": 80, "ws_vad_threshold": 2000000,
            "ws_vad_hangover_ms": 300, "ws_barge_in": false, "ws_sample_rate": 24000,
        }));
        assert_eq!(all.entries().len(), 12);
        assert_eq!(AudioSettings::from_json(&all.to_json()), Ok(all));
        assert_eq!(serde_json::to_value(all).expect("serialize"), all.to_json());
    }

    #[test]
    fn a_key_the_engine_does_not_name_a_null_and_a_wrong_type_are_each_refused_by_name() {
        // A non-processing engine flag is refused like a typo: a per-call argument must not be a way to widen
        // a source gate or change keying.
        for (sent, field) in [
            (json!({"received_from": true}), "received_from"),
            (json!({"echo_cancelation": false}), "echo_cancelation"),
            (json!({"echo_cancellation": null}), "echo_cancellation"),
            (json!({"echo_cancellation": "off"}), "echo_cancellation"),
            (json!({"ws_sample_rate": 16000.5}), "ws_sample_rate"),
            (json!({"ws_sample_rate": -8000}), "ws_sample_rate"),
            (json!({"ws_vad_engine": "loud"}), "ws_vad_engine"),
            (json!({"ws_vad_threshold": "high"}), "ws_vad_threshold"),
            (json!([]), "audio"),
        ] {
            let refusal = AudioSettings::from_json(&sent).expect_err("refused");
            assert_eq!(refusal.field, field, "{sent}");
            assert!(!refusal.allowed.is_empty(), "{sent}");
        }
        // The control: the same keys, spelled and typed right, are read.
        assert_eq!(read(json!({})), AudioSettings::default());
        assert_eq!(
            read(json!({"echo_cancellation": false})).echo_cancellation,
            Some(false)
        );
        assert_eq!(
            read(json!({"ws_vad_engine": "neural"})).ws_vad_engine,
            Some(VadEngine::Neural)
        );
    }

    #[test]
    fn the_echo_window_is_bounded_by_the_engine_and_by_the_tail_once_the_tail_is_on() {
        for delay in [15, 1_001, 0] {
            let refusal = refused(BotMedia::BotTurns, json!({"echo_delay_search_ms": delay}));
            assert_eq!(refusal.field, "echo_delay_search_ms");
            assert_eq!(refusal.allowed, "16 to 1000 ms");
            assert!(refusal.reason.contains("search window"), "{refusal:?}");
        }
        let tail = refused(
            BotMedia::BotTurns,
            json!({"echo_delay_search_ms": 1_001, "echo_long_tail": true}),
        );
        assert!(tail.reason.contains("tail length"), "{tail:?}");
        // The controls: both ends of each range are taken.
        for delay in [16, 256, 1_000] {
            for long_tail in [false, true] {
                let settings =
                    read(json!({"echo_delay_search_ms": delay, "echo_long_tail": long_tail}));
                assert_eq!(
                    check(BotMedia::BotTurns, &settings),
                    Ok(()),
                    "{delay} {long_tail}"
                );
            }
        }
    }

    #[test]
    fn a_canceller_posture_is_refused_without_the_canceller_it_configures() {
        // Raw has no canceller, so the engine would refuse the call.
        for key in ["echo_long_tail", "echo_residual_suppression"] {
            let refusal = refused(BotMedia::Raw, json!({ key: true }));
            assert_eq!(refusal.field, key);
            // And switched off on a preset that has it.
            let refusal = refused(
                BotMedia::BotTurns,
                json!({ key: true, "echo_cancellation": false }),
            );
            assert_eq!(refusal.field, key);
            // The controls: with the canceller on, from the preset or the bot's own setting, it is taken.
            assert_eq!(
                check(BotMedia::BotTurns, &read(json!({ key: true }))),
                Ok(())
            );
            assert_eq!(
                check(
                    BotMedia::Raw,
                    &read(json!({ key: true, "echo_cancellation": true }))
                ),
                Ok(())
            );
        }
    }

    #[test]
    fn the_wire_rate_takes_whole_kilohertz_from_8_to_48() {
        for rate in [7_000, 49_000, 16_500, 0] {
            let refusal = refused(BotMedia::Raw, json!({"ws_sample_rate": rate}));
            assert_eq!(refusal.field, "ws_sample_rate");
            assert_eq!(refusal.allowed, "a multiple of 1000 from 8000 to 48000 Hz");
        }
        for rate in [8_000, 16_000, 24_000, 48_000] {
            assert_eq!(
                check(BotMedia::Raw, &read(json!({"ws_sample_rate": rate}))),
                Ok(())
            );
        }
    }

    #[test]
    fn the_three_settings_neither_engine_checks_are_held_to_our_bounds() {
        for (key, outside, inside) in [
            ("ws_vad_min_speech_ms", vec![1_001], vec![0, 100, 1_000]),
            (
                "ws_vad_threshold",
                vec![0, -5, 1_073_741_825],
                vec![1, 1_000_000, 1_073_741_824],
            ),
            ("ws_vad_hangover_ms", vec![2_001], vec![0, 200, 2_000]),
        ] {
            for value in outside {
                let refusal = refused(BotMedia::EngineTurns, json!({ key: value }));
                assert_eq!(refusal.field, key, "{value}");
            }
            for value in inside {
                assert_eq!(
                    check(BotMedia::EngineTurns, &read(json!({ key: value }))),
                    Ok(()),
                    "{key} {value}"
                );
            }
        }
    }

    #[test]
    fn the_effective_set_is_the_bots_own_over_its_preset_over_the_engines_defaults() {
        let none = AudioSettings::default();
        let engine_turns = effective(BotMedia::EngineTurns, &none);
        assert!(engine_turns.echo_cancellation && engine_turns.noise_suppression);
        assert!(engine_turns.ws_vad && engine_turns.ws_barge_in);
        assert_eq!(engine_turns.ws_vad_engine, VadEngine::Neural);
        assert_eq!(engine_turns.ws_vad_min_speech_ms, 100);
        assert_eq!(engine_turns.ws_sample_rate, Some(16_000));
        // What the preset leaves alone is the engine's.
        assert_eq!(engine_turns.echo_delay_search_ms, 256);
        assert_eq!(engine_turns.ws_vad_threshold, 1_000_000);
        assert_eq!(engine_turns.ws_vad_hangover_ms, 200);
        let bot_turns = effective(BotMedia::BotTurns, &none);
        assert!(bot_turns.echo_cancellation && !bot_turns.noise_suppression);
        assert!(!bot_turns.detects_speech());
        assert_eq!(bot_turns.ws_vad_engine, VadEngine::Energy);
        let raw = effective(BotMedia::Raw, &none);
        assert!(!raw.echo_cancellation && !raw.noise_suppression && !raw.detects_speech());
        assert_eq!(raw.ws_sample_rate, Some(16_000));

        // The bot's own setting wins, and only for what it sets.
        let changed = effective(
            BotMedia::BotTurns,
            &read(json!({"echo_cancellation": false, "ws_vad_hangover_ms": 300})),
        );
        assert_eq!(
            changed,
            EffectiveAudio {
                echo_cancellation: false,
                ws_vad_hangover_ms: 300,
                ..bot_turns
            }
        );
    }

    #[test]
    fn media_flags_carry_only_what_the_bot_changes_and_nothing_when_it_changes_nothing() {
        assert_eq!(AudioSettings::default().media_flags(), None);
        let flags = read(json!({"echo_cancellation": false}))
            .media_flags()
            .expect("flags");
        assert_eq!(Value::Object(flags), json!({"echo_cancellation": false}));
        // A setting equal to the preset's is still the bot's own and still sent: it pins the value against a
        // preset that may move.
        let flags = read(json!({"echo_cancellation": true, "ws_sample_rate": 16000}))
            .media_flags()
            .expect("flags");
        assert_eq!(
            Value::Object(flags),
            json!({"echo_cancellation": true, "ws_sample_rate": 16000})
        );
    }

    #[test]
    fn the_catalogue_lists_every_setting_once_with_each_presets_value() {
        let catalogue = catalogue();
        assert_eq!(
            catalogue
                .iter()
                .map(|each| each.setting)
                .collect::<Vec<_>>(),
            Setting::ALL.to_vec()
        );
        let echo = &catalogue[0];
        assert_eq!(echo.presets.engine_turns, json!(true));
        assert_eq!(echo.presets.bot_turns, json!(true));
        assert_eq!(echo.presets.raw, json!(false));
        let rate = catalogue
            .iter()
            .find(|each| each.setting == Setting::WsSampleRate)
            .expect("rate");
        assert_eq!(rate.engine_default, Value::Null);
        assert_eq!(rate.step, Some(1_000));
        let engine = catalogue
            .iter()
            .find(|each| each.setting == Setting::WsVadEngine)
            .expect("engine");
        assert_eq!(engine.choices, ["energy", "neural"]);
        assert_eq!(engine.presets.engine_turns, json!("neural"));
        assert_eq!(engine.presets.bot_turns, json!("energy"));
        for each in &catalogue {
            assert!(!each.describes.is_empty(), "{:?}", each.setting);
        }
    }
}
