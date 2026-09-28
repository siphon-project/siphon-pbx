//! Turning text into a WAV file with a voice an organisation has configured.
//!
//! One call per generation, built for whichever dialect the voice's provider speaks, read back as a WAV
//! file, and handed to [`crate::prompts`] as though it had been uploaded. Nothing else changes: a
//! generated prompt is an ordinary prompt, stored and played exactly as a recorded one is, so the call
//! path is untouched and a prompt already in the library needs no network to play.
//!
//! **What leaves the machine is the prompt text, and nothing else.** No caller's audio, no call detail,
//! no identity. That is worth stating precisely because it is the narrow case: a later feature that
//! recognised speech or answered a caller would send a caller's *voice* to a provider, which is a
//! materially different thing to agree to, and this module is not it.
//!
//! **Order is the failure story.** The generation happens before anything is written: the endpoint is
//! called, the answer is checked to be a WAV file, and only then does a prompt row exist. So a
//! generation that fails leaves nothing behind — no row, no file in the prompt store, no half-written
//! audio — not because anything is cleaned up, but because nothing was created. What the editor shows is
//! the provider's own reason, read out of its answer.
//!
//! The three dialects were each read from the provider's published interface and differ in ways worth
//! keeping in one place: one puts the model and the output format in the query string while the others
//! put everything in the body, one takes a dated version header, and the authorization schemes are not
//! the same word. Nothing here is inferred from another provider's shape.

use std::time::Duration;

use crate::ai::https::{self, HttpError, Limits, Request};
use crate::ai::providers::{ApiKey, ConfiguredVoice, ProviderKind};
use crate::error::{Error, Result};

/// The most text one generation may carry. A prompt is an announcement, a menu or a greeting, not an
/// audiobook, and the ceiling below is sized from this.
pub const MAX_TEXT_CHARS: usize = 2000;

/// How long a generation may take in total. Synthesis of a few sentences is seconds; this is the point
/// at which an endpoint is not answering rather than being slow.
pub const DEADLINE: Duration = Duration::from_secs(45);

/// The most audio one generation may return.
///
/// [`MAX_TEXT_CHARS`] of speech is about two and a half minutes, which at the 24 kHz 16-bit mono asked
/// for below is roughly 7 MB, so this leaves comfortable room and is still well under
/// [`crate::prompts::MAX_PROMPT_BYTES`]. An endpoint that answers with more than this is refused rather
/// than stored: a prompt is seconds of audio, and an endpoint is not trusted to agree.
pub const MAX_AUDIO_BYTES: usize = 12 * 1024 * 1024;

/// The ceiling has to sit between two other constants, so it is checked when the crate compiles rather
/// than when a test runs: under what a prompt may be at all, and over what the longest text can speak to.
/// Change any of the three and the build says so.
const _: () = {
    assert!(MAX_AUDIO_BYTES < crate::prompts::MAX_PROMPT_BYTES);
    // 16-bit mono at the rate asked for below, against the most text one generation may carry at a
    // generous 13 characters a second of speech.
    assert!(MAX_AUDIO_BYTES > MAX_TEXT_CHARS / 13 * SAMPLE_RATE as usize * 2);
};

/// The sample rate asked for where the provider lets one be asked for. 24 kHz is documented by each of
/// those, is more than a call needs, and leaves the resampling to the media engine, which does it for
/// every uploaded prompt already.
const SAMPLE_RATE: u32 = 24_000;

/// The version header one provider requires. Its interface only answers a refusal as JSON from this
/// version onwards; an older one answers plain text, so this is what makes a reason readable.
const CARTESIA_VERSION: &str = "2026-08-14";

/// The longest snippet of an unrecognised refusal body repeated back. Enough to be a clue, bounded so a
/// provider cannot write the console's page for it.
const MAX_REFUSAL_SNIPPET: usize = 200;

/// Why a generation did not produce audio. Every variant is safe to show an administrator, and none
/// carries the provider's key.
#[derive(Debug, thiserror::Error)]
pub enum SpeechError {
    /// The text itself is not something to speak.
    #[error("{0}")]
    Text(String),
    /// The endpoint could not be reached, or did not answer in time.
    #[error("{provider} could not be reached: {reason}")]
    Unreachable { provider: String, reason: String },
    /// The provider refused, and this is its own reason.
    #[error("{provider} refused to speak this text ({status}): {reason}")]
    Refused {
        provider: String,
        status: u16,
        reason: String,
    },
    /// The answer was not audio this can store.
    #[error("{provider} answered with something that is not a WAV file: {reason}")]
    NotAudio { provider: String, reason: String },
    /// The voice is stored but not usable as it stands. Settings are checked when they are saved, so this
    /// only happens to a row changed behind the console's back.
    #[error("the voice \u{201c}{voice}\u{201d} is not fully configured: {reason}")]
    NotConfigured { voice: String, reason: String },
}

impl From<SpeechError> for Error {
    /// A generation that fails is the request's outcome, not a fault of the server: the text, the
    /// provider's refusal and an endpoint that is not there are all things an administrator fixes, so
    /// each is reported as it is rather than as an internal error.
    fn from(error: SpeechError) -> Self {
        Self::Invalid(error.to_string())
    }
}

/// The text as it will be spoken: trimmed, and something to say.
pub fn checked_text(text: &str) -> std::result::Result<&str, SpeechError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(SpeechError::Text(
            "there is no text to speak: write what the prompt should say".to_owned(),
        ));
    }
    let characters = trimmed.chars().count();
    if characters > MAX_TEXT_CHARS {
        return Err(SpeechError::Text(format!(
            "a prompt may be at most {MAX_TEXT_CHARS} characters of text, and this is {characters}"
        )));
    }
    Ok(trimmed)
}

/// The whole URL a generation with this voice sends to: the provider's base URL and its kind's path.
///
/// None where the voice's provider does not turn text into speech at all, which a voice cannot be created
/// on and so only happens to a row changed behind the console's back. [`synthesise`] reports that as what
/// it is rather than sending a request somewhere there is no route.
pub fn endpoint_url(voice: &ConfiguredVoice) -> Option<String> {
    voice
        .kind
        .speech_path()
        .map(|path| format!("{}{path}", voice.base_url))
}

/// The one request this voice's provider takes to speak `text`.
///
/// Each shape is the provider's own, read from its published interface: the authorization scheme, where
/// the model and the output format go, and how a WAV container is asked for. They are not
/// interchangeable and nothing here is copied from one to another.
fn request(voice: &ConfiguredVoice, text: &str) -> std::result::Result<Request, HttpError> {
    // Unreachable through `synthesise`, which refuses such a voice by name first; stated rather than
    // unwrapped so a kind added later gets an error instead of a panic on a live generation.
    let url = endpoint_url(voice).ok_or_else(|| {
        HttpError::Url(format!(
            "{} does not turn text into speech, so there is no address to send this to",
            voice.provider_name
        ))
    })?;
    let body = match voice.kind {
        // Model, text, voice and the output format all in the body; a WAV container is asked for
        // explicitly, with the encoding and rate inside it.
        ProviderKind::Cartesia => serde_json::json!({
            "model_id": voice.model,
            "transcript": text,
            "voice": voice.voice,
            "output_format": {
                "container": "wav",
                "encoding": "pcm_s16le",
                "sample_rate": SAMPLE_RATE,
            },
        }),
        // Only the text is in the body: the model and the output format are query parameters, which is
        // this provider's shape and nobody else's. `linear16` is its name for 16-bit signed
        // little-endian PCM, and `container=wav` puts a RIFF header in front of it.
        ProviderKind::Deepgram => serde_json::json!({ "text": text }),
        // The `audio/speech` shape: model, input, voice and a response format by name.
        ProviderKind::OpenAiCompatible => serde_json::json!({
            "model": voice.model,
            "input": text,
            "voice": voice.voice,
            "response_format": "wav",
        }),
        // This kind serves a language model and nothing else, so `endpoint_url` returned none above and
        // this arm is unreachable. Kept explicit rather than folded into a wildcard so that adding a kind
        // that *does* speak is a compile error here, where its body shape has to be written.
        ProviderKind::MessagesApi => {
            return Err(HttpError::Url(format!(
                "{} does not turn text into speech",
                voice.provider_name
            )));
        }
    };
    let url = match voice.kind {
        ProviderKind::Deepgram => format!(
            "{url}?model={}&encoding=linear16&container=wav&sample_rate={SAMPLE_RATE}",
            query_escaped(&voice.model)
        ),
        ProviderKind::Cartesia | ProviderKind::OpenAiCompatible | ProviderKind::MessagesApi => url,
    };
    let body = serde_json::to_vec(&body).map_err(|error| {
        // The value above is built here from checked fields, so this cannot happen; if it ever did,
        // saying so beats sending something partial.
        HttpError::Url(format!("the request body could not be built: {error}"))
    })?;
    let mut request = Request::post(&url, "application/json", body)?;
    if voice.kind == ProviderKind::Cartesia {
        request = request.header("cartesia-version", CARTESIA_VERSION)?;
    }
    if let Some(key) = &voice.api_key {
        request = request.secret_header(
            "authorization",
            &format!("{} {}", authorization_scheme(voice.kind), key.as_str()),
        )?;
    }
    Ok(request)
}

/// The word in front of the key in the `Authorization` header. They are not all `Bearer`, and sending
/// the wrong one reads as a wrong key.
fn authorization_scheme(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Cartesia | ProviderKind::OpenAiCompatible => "Bearer",
        ProviderKind::Deepgram => "Token",
        // It takes the bare key in a header of its own rather than an `Authorization` scheme, so no word
        // in front of it is the right one. Unreachable for a generation, since it does not speak.
        ProviderKind::MessagesApi => "Bearer",
    }
}

/// A model identifier in a query string. The identifiers are printable ASCII without spaces already
/// (`providers::checked_identifier`), so this covers the few characters that would still change the
/// query's meaning rather than being a general escaper.
fn query_escaped(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '&' => "%26".to_owned(),
            '=' => "%3D".to_owned(),
            '?' => "%3F".to_owned(),
            '#' => "%23".to_owned(),
            '%' => "%25".to_owned(),
            '+' => "%2B".to_owned(),
            other => other.to_string(),
        })
        .collect()
}

/// Whether these bytes are a RIFF/WAVE file at all. Checked before anything is stored so the message
/// names the provider rather than being a complaint about an upload nobody made.
fn looks_like_a_wav_file(bytes: &[u8]) -> bool {
    bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE"
}

/// The reason out of a provider's refusal.
///
/// Each of the three names the human-readable field differently, and one has two shapes of its own, so
/// every documented field is tried before falling back to a bounded snippet of whatever arrived. The
/// key is scrubbed at the end: an endpoint that echoed the `Authorization` header back would otherwise
/// write the credential into a message, an audit entry or a log line.
fn refusal_reason(kind: ProviderKind, body: &[u8], key: Option<&ApiKey>) -> String {
    let text = String::from_utf8_lossy(body);
    let parsed: Option<serde_json::Value> = serde_json::from_str(&text).ok();
    let field = |value: &serde_json::Value, path: &[&str]| -> Option<String> {
        let mut at = value;
        for step in path {
            at = at.get(step)?;
        }
        at.as_str()
            .map(str::trim)
            .filter(|found| !found.is_empty())
            .map(str::to_owned)
    };
    let found = parsed.as_ref().and_then(|value| {
        let paths: &[&[&str]] = match kind {
            ProviderKind::Cartesia => &[&["message"], &["title"], &["error_code"]],
            ProviderKind::Deepgram => &[&["message"], &["err_msg"], &["reason"]],
            ProviderKind::OpenAiCompatible => &[&["error", "message"], &["message"], &["detail"]],
            // Reached only through a base URL pointed at something unexpected, since this kind does not
            // speak; its refusals nest the message under `error`.
            ProviderKind::MessagesApi => &[&["error", "message"], &["message"], &["detail"]],
        };
        paths.iter().find_map(|path| field(value, path))
    });
    let reason = found.unwrap_or_else(|| snippet(&text));
    scrubbed(reason, key)
}

/// A bounded, single-line snippet of a body in no shape this recognises.
fn snippet(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return "it gave no reason".to_owned();
    }
    if cleaned.chars().count() <= MAX_REFUSAL_SNIPPET {
        return cleaned;
    }
    let kept: String = cleaned.chars().take(MAX_REFUSAL_SNIPPET).collect();
    format!("{kept}\u{2026}")
}

/// A message with the key taken out of it, whatever it was doing there.
fn scrubbed(message: String, key: Option<&ApiKey>) -> String {
    match key {
        Some(key) if !key.as_str().is_empty() && message.contains(key.as_str()) => message.replace(
            key.as_str(),
            "(the key, which the provider echoed back and is not shown)",
        ),
        _ => message,
    }
}

/// Speak `text` with `voice`, and return the WAV file the provider produced.
///
/// The bytes are checked to be a WAV file here and validated in full by [`crate::wav::normalise`] when
/// the prompt is stored, so nothing that is not audio, and nothing cut short, ever becomes a prompt.
pub async fn synthesise(
    voice: &ConfiguredVoice,
    text: &str,
) -> std::result::Result<Vec<u8>, SpeechError> {
    let text = checked_text(text)?;
    let provider = voice.provider_name.clone();
    let unreachable = |reason: String| SpeechError::Unreachable {
        provider: provider.clone(),
        reason,
    };
    // Stored settings are checked when they are saved, so this can only be a row changed behind the
    // console's back. Said as what it is rather than sent as a null field the provider complains about,
    // and rather than reported as an endpoint that could not be reached, which it can.
    if voice.kind.speech_path().is_none() {
        return Err(SpeechError::NotConfigured {
            voice: voice.voice_name.clone(),
            reason: "its provider does not turn text into speech at all".to_owned(),
        });
    }
    if voice.kind.needs_a_voice_identifier() && voice.voice.is_none() {
        return Err(SpeechError::NotConfigured {
            voice: voice.voice_name.clone(),
            reason: "it has no voice identifier, which its provider needs beside the model"
                .to_owned(),
        });
    }
    let request = request(voice, text).map_err(|error| unreachable(error.to_string()))?;
    let response = https::send(
        request,
        Limits {
            deadline: DEADLINE,
            max_response_bytes: MAX_AUDIO_BYTES,
        },
    )
    .await
    // Every way this can fail — nothing listening, a certificate, a deadline, an answer over the
    // ceiling — is the same thing to an administrator: the endpoint did not give us usable audio. Each
    // error already says which, and none of them carries the credential.
    .map_err(|error| unreachable(error.to_string()))?;
    if !response.is_success() {
        return Err(SpeechError::Refused {
            provider,
            status: response.status,
            reason: refusal_reason(voice.kind, &response.body, voice.api_key.as_ref()),
        });
    }
    if !looks_like_a_wav_file(&response.body) {
        // A 200 carrying a JSON error happens; the provider's own reason is better than "not a WAV".
        let reason = if response.body.is_empty() {
            "it answered with no audio at all".to_owned()
        } else if response
            .content_type
            .as_deref()
            .is_some_and(|content_type| content_type.contains("json"))
            || response.body.starts_with(b"{")
        {
            refusal_reason(voice.kind, &response.body, voice.api_key.as_ref())
        } else {
            format!(
                "it answered {} bytes of {}",
                response.body.len(),
                response
                    .content_type
                    .as_deref()
                    .unwrap_or("an unnamed type")
            )
        };
        return Err(SpeechError::NotAudio { provider, reason });
    }
    Ok(response.body)
}

/// Speak `text` with the organisation's voice `id`, opening the provider's key under the master key.
pub async fn generate(
    database: &crate::db::Database,
    master_key: Option<&crate::seal::MasterKey>,
    tenant: &crate::TenantId,
    id: &crate::AiVoiceId,
    text: &str,
) -> Result<Vec<u8>> {
    // Refused before the key is opened: text that cannot be spoken needs no credential.
    checked_text(text)?;
    let voice = crate::ai::providers::configured_voice(database, master_key, tenant, id).await?;
    let audio = synthesise(&voice, text).await?;
    tracing::info!(
        provider = %voice.provider_name,
        voice = %voice.voice_name,
        characters = text.trim().chars().count(),
        audio_bytes = audio.len(),
        "a prompt was generated from text"
    );
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk_secret_do_not_print_me";

    fn voice(kind: ProviderKind, base_url: &str, key: Option<&str>) -> ConfiguredVoice {
        ConfiguredVoice {
            kind,
            base_url: base_url.to_owned(),
            api_key: key.map(ApiKey::new),
            model: match kind {
                ProviderKind::Cartesia => "sonic-3.6".to_owned(),
                ProviderKind::Deepgram => "aura-2-thalia-en".to_owned(),
                ProviderKind::OpenAiCompatible | ProviderKind::MessagesApi => {
                    "a-speech-model".to_owned()
                }
            },
            voice: kind
                .needs_a_voice_identifier()
                .then(|| "db6b0ed5-d5d3-463d-ae85-518a07d3c2b4".to_owned()),
            provider_name: "Speech".to_owned(),
            voice_name: "Receptionist".to_owned(),
        }
    }

    /// The URL one request would go to, read back out of the built request, which also proves a
    /// request's `Debug` is safe to log whichever provider it is for.
    fn built_url(kind: ProviderKind, base_url: &str, key: Option<&str>) -> String {
        let voice = voice(kind, base_url, key);
        let request = request(&voice, "Thank you for calling.").expect("a request");
        let debug = format!("{request:?}");
        if let Some(key) = key {
            assert!(!debug.contains(key), "the key leaks into {debug}");
        }
        debug
            .split("uri: ")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .unwrap_or_default()
            .to_owned()
    }

    #[test]
    fn a_wav_file_is_recognised_by_its_riff_and_wave_marks_and_nothing_else_is() {
        let mut wav = b"RIFF".to_vec();
        wav.extend(36u32.to_le_bytes());
        wav.extend(b"WAVEfmt ");
        assert!(looks_like_a_wav_file(&wav));
        assert!(!looks_like_a_wav_file(b""));
        assert!(!looks_like_a_wav_file(b"RIFF"));
        assert!(!looks_like_a_wav_file(br#"{"error":{"message":"no"}}"#));
        assert!(!looks_like_a_wav_file(
            b"ID3\x03\x00\x00\x00\x00\x00\x00\x00\x00"
        ));
        // A RIFF file that is not WAVE (an AVI, say) is not a prompt.
        let mut avi = b"RIFF".to_vec();
        avi.extend(36u32.to_le_bytes());
        avi.extend(b"AVI LIST");
        assert!(!looks_like_a_wav_file(&avi));
    }

    #[test]
    fn text_is_trimmed_and_bounded_and_empty_text_says_what_to_do() {
        assert_eq!(checked_text("  Hello  ").expect("text"), "Hello");
        let message = match checked_text("   ") {
            Err(SpeechError::Text(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(
            message.contains("write what the prompt should say"),
            "{message}"
        );
        let long = "a".repeat(MAX_TEXT_CHARS + 1);
        assert!(matches!(checked_text(&long), Err(SpeechError::Text(_))));
        assert!(checked_text(&"a".repeat(MAX_TEXT_CHARS)).is_ok());
    }

    #[test]
    fn the_url_a_generation_uses_is_the_base_url_and_the_kinds_own_path() {
        assert_eq!(
            endpoint_url(&voice(
                ProviderKind::Cartesia,
                "https://api.cartesia.ai",
                None
            )),
            Some("https://api.cartesia.ai/tts/bytes".to_owned())
        );
        assert_eq!(
            endpoint_url(&voice(
                ProviderKind::Deepgram,
                "https://api.deepgram.com",
                None
            )),
            Some("https://api.deepgram.com/v1/speak".to_owned())
        );
        // A self-hosted endpoint is the same path on a base URL of its own, which is the whole point of
        // configuring a provider by base URL.
        assert_eq!(
            endpoint_url(&voice(
                ProviderKind::OpenAiCompatible,
                "http://127.0.0.1:8000",
                None
            )),
            Some("http://127.0.0.1:8000/v1/audio/speech".to_owned())
        );
        // A base URL with a path prefix keeps it.
        assert_eq!(
            endpoint_url(&voice(
                ProviderKind::OpenAiCompatible,
                "https://gateway.example.com/speech",
                None
            )),
            Some("https://gateway.example.com/speech/v1/audio/speech".to_owned())
        );
    }

    #[test]
    fn the_model_and_output_format_go_in_the_query_string_for_the_one_provider_that_takes_them_there()
     {
        let url = built_url(
            ProviderKind::Deepgram,
            "https://api.deepgram.com",
            Some(KEY),
        );
        assert!(url.contains("/v1/speak?"), "{url}");
        assert!(url.contains("model=aura-2-thalia-en"), "{url}");
        assert!(url.contains("encoding=linear16"), "{url}");
        assert!(url.contains("container=wav"), "{url}");
        assert!(url.contains("sample_rate=24000"), "{url}");
        // The others carry none of it in the URL.
        for kind in [ProviderKind::Cartesia, ProviderKind::OpenAiCompatible] {
            let url = built_url(kind, "https://api.example.com", Some(KEY));
            assert!(!url.contains('?'), "{kind:?}: {url}");
        }
    }

    #[tokio::test]
    async fn a_stored_voice_missing_the_identifier_its_provider_needs_says_so_and_sends_nothing() {
        // An address nothing listens on, so reaching it at all would be an Unreachable rather than this.
        let mut missing = voice(ProviderKind::Cartesia, "http://127.0.0.1:1", Some(KEY));
        missing.voice = None;
        let error = synthesise(&missing, "Hello.")
            .await
            .expect_err("a voice with no identifier");
        match &error {
            SpeechError::NotConfigured { voice, reason } => {
                assert_eq!(voice, "Receptionist");
                assert!(reason.contains("voice identifier"), "{reason}");
            }
            other => panic!("expected a configuration refusal, got {other:?}"),
        }
        // The kind whose model names the voice never had one to miss, so it gets as far as the endpoint.
        let named = voice(ProviderKind::Deepgram, "http://127.0.0.1:1", Some(KEY));
        assert!(matches!(
            synthesise(&named, "Hello.").await,
            Err(SpeechError::Unreachable { .. })
        ));
    }

    #[test]
    fn the_authorization_scheme_is_the_one_each_provider_publishes() {
        assert_eq!(authorization_scheme(ProviderKind::Cartesia), "Bearer");
        assert_eq!(
            authorization_scheme(ProviderKind::OpenAiCompatible),
            "Bearer"
        );
        // Not Bearer: sending the wrong word here reads to an administrator as a wrong key.
        assert_eq!(authorization_scheme(ProviderKind::Deepgram), "Token");
    }

    /// A voice can only exist on a provider that speaks, so a stored one that does not is a row changed
    /// behind the console's back. It has to be said as that rather than sent as a request to a path the
    /// provider does not serve, and it has to be refused before the key is opened.
    #[tokio::test]
    async fn a_voice_on_a_provider_that_does_not_speak_says_so_and_sends_nothing() {
        // An address nothing listens on, so reaching it at all would be an Unreachable rather than this.
        let mut wrong = voice(ProviderKind::MessagesApi, "http://127.0.0.1:1", Some(KEY));
        wrong.voice = None;
        assert_eq!(endpoint_url(&wrong), None);
        let error = synthesise(&wrong, "Thank you for calling.")
            .await
            .expect_err("a provider that does not speak");
        match &error {
            SpeechError::NotConfigured { voice, reason } => {
                assert_eq!(voice, "Receptionist");
                assert!(
                    reason.contains("does not turn text into speech"),
                    "{reason}"
                );
            }
            other => panic!("expected NotConfigured, got {other:?}"),
        }
        // And one that does speak IS sent, so the assertion above is not passing because nothing is ever
        // sent to anything.
        let right = voice(ProviderKind::Cartesia, "http://127.0.0.1:1", Some(KEY));
        assert!(matches!(
            synthesise(&right, "Thank you for calling.").await,
            Err(SpeechError::Unreachable { .. })
        ));
    }

    #[test]
    fn a_model_identifier_cannot_add_a_query_parameter_of_its_own() {
        assert_eq!(query_escaped("aura-2-thalia-en"), "aura-2-thalia-en");
        assert_eq!(
            query_escaped("model&container=none"),
            "model%26container%3Dnone"
        );
        assert_eq!(query_escaped("a#b?c%d+e"), "a%23b%3Fc%25d%2Be");
    }

    #[test]
    fn a_refusal_reason_comes_from_each_providers_own_field() {
        assert_eq!(
            refusal_reason(
                ProviderKind::Cartesia,
                br#"{"error_code":"unauthorized","title":"Unauthorized","message":"the key is not valid","request_id":"r1"}"#,
                None
            ),
            "the key is not valid"
        );
        assert_eq!(
            refusal_reason(
                ProviderKind::Deepgram,
                br#"{"category":"UNAUTHORIZED","message":"project not found","request_id":"r2"}"#,
                None
            ),
            "project not found"
        );
        // The same provider's older shape names the field differently, and both are read.
        assert_eq!(
            refusal_reason(
                ProviderKind::Deepgram,
                br#"{"err_code":"INVALID_AUTH","err_msg":"credentials are invalid","request_id":"r3"}"#,
                None
            ),
            "credentials are invalid"
        );
        assert_eq!(
            refusal_reason(
                ProviderKind::OpenAiCompatible,
                br#"{"error":{"message":"the voice is unknown","type":"invalid_request_error","param":"voice","code":null}}"#,
                None
            ),
            "the voice is unknown"
        );
    }

    #[test]
    fn a_refusal_in_no_shape_we_know_comes_back_as_a_bounded_single_line_snippet() {
        assert_eq!(
            refusal_reason(ProviderKind::Cartesia, b"Unauthorized\n", None),
            "Unauthorized"
        );
        assert_eq!(
            refusal_reason(ProviderKind::Deepgram, b"  too\r\n  many   words  ", None),
            "too many words"
        );
        assert_eq!(
            refusal_reason(ProviderKind::OpenAiCompatible, b"", None),
            "it gave no reason"
        );
        let long = vec![b'x'; 4096];
        let reason = refusal_reason(ProviderKind::Cartesia, &long, None);
        assert_eq!(reason.chars().count(), MAX_REFUSAL_SNIPPET + 1);
        assert!(reason.ends_with('\u{2026}'), "{reason}");
        // A body with no reason in a shape we know still falls back rather than coming back empty.
        assert_eq!(
            refusal_reason(ProviderKind::Cartesia, br#"{"unexpected":true}"#, None),
            "{\"unexpected\":true}"
        );
    }

    #[test]
    fn a_provider_that_echoes_the_key_back_does_not_get_it_into_the_message() {
        let body = format!(r#"{{"message":"Bearer {KEY} was rejected"}}"#);
        let reason = refusal_reason(
            ProviderKind::Cartesia,
            body.as_bytes(),
            Some(&ApiKey::new(KEY)),
        );
        assert!(!reason.contains(KEY), "the key leaks into {reason}");
        assert!(reason.contains("echoed back"), "{reason}");
        // And out of an unrecognised body too, which is the path that repeats bytes verbatim.
        let raw = format!("401: token {KEY} unknown");
        let reason = refusal_reason(
            ProviderKind::Deepgram,
            raw.as_bytes(),
            Some(&ApiKey::new(KEY)),
        );
        assert!(!reason.contains(KEY), "the key leaks into {reason}");
    }

    #[test]
    fn a_generation_failure_is_reported_as_the_requests_outcome_and_names_the_provider() {
        let refused = SpeechError::Refused {
            provider: "Speech".to_owned(),
            status: 401,
            reason: "the key is not valid".to_owned(),
        };
        let message = Error::from(refused).to_string();
        assert!(message.contains("Speech"), "{message}");
        assert!(message.contains("401"), "{message}");
        assert!(message.contains("the key is not valid"), "{message}");
        // Invalid, so the API answers 422 rather than 500: it is the administrator's to fix.
        assert!(matches!(
            Error::from(SpeechError::Text("no text".to_owned())),
            Error::Invalid(_)
        ));
    }

    /// A stub endpoint speaking one provider's dialect: it answers `answer` and hands back what it read.
    async fn serving(answer: Vec<u8>) -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub");
        let address = listener
            .local_addr()
            .expect("the stub's address")
            .to_string();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut seen = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let count = match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                seen.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&seen).into_owned();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length: usize = text
                        .to_ascii_lowercase()
                        .split("content-length:")
                        .nth(1)
                        .and_then(|rest| rest.split("\r\n").next())
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    if seen.len() >= head_end + 4 + length {
                        break;
                    }
                }
            }
            let _ = stream.write_all(&answer).await;
            let _ = stream.flush().await;
            let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
        });
        (address, receiver)
    }

    fn answer(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    /// A minimal WAV file of silence, as a provider would answer with.
    fn wav_file(samples: usize) -> Vec<u8> {
        let data_len = (samples * 2) as u32;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((36 + data_len).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(SAMPLE_RATE.to_le_bytes());
        bytes.extend((SAMPLE_RATE * 2).to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_len.to_le_bytes());
        bytes.extend(std::iter::repeat_n(0u8, data_len as usize));
        bytes
    }

    #[tokio::test]
    async fn each_dialect_sends_what_its_provider_publishes_and_the_wav_comes_back() {
        let expected: [(ProviderKind, &[&str], &[&str]); 3] = [
            (
                ProviderKind::Cartesia,
                &[
                    "POST /tts/bytes HTTP/1.1",
                    "cartesia-version: 2026-08-14",
                    "authorization: Bearer ",
                ],
                &[
                    "\"model_id\":\"sonic-3.6\"",
                    "\"transcript\":\"Thank you for calling.\"",
                    "\"container\":\"wav\"",
                    "\"encoding\":\"pcm_s16le\"",
                    "\"sample_rate\":24000",
                ],
            ),
            (
                ProviderKind::Deepgram,
                &[
                    "POST /v1/speak?model=aura-2-thalia-en&encoding=linear16&container=wav&sample_rate=24000 HTTP/1.1",
                    "authorization: Token ",
                ],
                &["\"text\":\"Thank you for calling.\""],
            ),
            (
                ProviderKind::OpenAiCompatible,
                &["POST /v1/audio/speech HTTP/1.1", "authorization: Bearer "],
                &[
                    "\"model\":\"a-speech-model\"",
                    "\"input\":\"Thank you for calling.\"",
                    "\"response_format\":\"wav\"",
                ],
            ),
        ];
        for (kind, in_head, in_body) in expected {
            let audio = wav_file(2400);
            let (address, request) = serving(answer("200 OK", "audio/wav", &audio)).await;
            let spoken = synthesise(
                &voice(kind, &format!("http://{address}"), Some(KEY)),
                " Thank you for calling. ",
            )
            .await
            .unwrap_or_else(|error| panic!("{kind:?}: {error}"));
            assert_eq!(spoken, audio, "{kind:?}");
            let seen = request.await.expect("the request the stub read");
            for expected in in_head.iter().chain(in_body.iter()) {
                assert!(
                    seen.contains(expected),
                    "{kind:?} did not send {expected:?} in\n{seen}"
                );
            }
            // The one provider whose model rides the query string must not also put it in the body.
            if kind == ProviderKind::Deepgram {
                assert!(!seen.contains("\"model\""), "{kind:?}: {seen}");
            }
        }
    }

    #[tokio::test]
    async fn a_voice_with_no_key_sends_no_authorization_header_at_all() {
        // A self-hosted endpoint on loopback may need none, and sending an empty one would look like a
        // wrong key rather than none.
        let audio = wav_file(240);
        let (address, request) = serving(answer("200 OK", "audio/wav", &audio)).await;
        synthesise(
            &voice(
                ProviderKind::OpenAiCompatible,
                &format!("http://{address}"),
                None,
            ),
            "Hello.",
        )
        .await
        .expect("audio");
        let seen = request.await.expect("the request");
        assert!(
            !seen.to_ascii_lowercase().contains("authorization"),
            "{seen}"
        );
    }

    #[tokio::test]
    async fn a_refusal_surfaces_the_providers_own_reason_and_nothing_is_produced() {
        let (address, _) = serving(answer(
            "401 Unauthorized",
            "application/json",
            br#"{"error":{"message":"Incorrect API key provided."}}"#,
        ))
        .await;
        let error = synthesise(
            &voice(
                ProviderKind::OpenAiCompatible,
                &format!("http://{address}"),
                Some(KEY),
            ),
            "Hello.",
        )
        .await
        .expect_err("a refusal");
        match &error {
            SpeechError::Refused {
                provider,
                status,
                reason,
            } => {
                assert_eq!(provider, "Speech");
                assert_eq!(*status, 401);
                assert_eq!(reason, "Incorrect API key provided.");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(!error.to_string().contains(KEY), "{error}");
    }

    #[tokio::test]
    async fn an_answer_that_is_not_a_wav_file_is_refused_with_what_arrived_instead() {
        // A 200 carrying JSON happens, and the provider's own reason beats "that is not a WAV file".
        let (address, _) = serving(answer(
            "200 OK",
            "application/json",
            br#"{"error":{"message":"the model is still loading"}}"#,
        ))
        .await;
        let error = synthesise(
            &voice(
                ProviderKind::OpenAiCompatible,
                &format!("http://{address}"),
                Some(KEY),
            ),
            "Hello.",
        )
        .await
        .expect_err("not audio");
        match &error {
            SpeechError::NotAudio { reason, .. } => {
                assert_eq!(reason, "the model is still loading")
            }
            other => panic!("expected not-audio, got {other:?}"),
        }

        // A 200 carrying some other audio format says what arrived, so a wrong output setting is
        // recognisable rather than mysterious.
        let (address, _) = serving(answer(
            "200 OK",
            "audio/mpeg",
            b"ID3\x03\x00\x00\x00\x00\x00\x00",
        ))
        .await;
        let error = synthesise(
            &voice(
                ProviderKind::Cartesia,
                &format!("http://{address}"),
                Some(KEY),
            ),
            "Hello.",
        )
        .await
        .expect_err("not a wav");
        let message = error.to_string();
        assert!(message.contains("audio/mpeg"), "{message}");

        // And an empty 200 says so rather than storing nothing.
        let (address, _) = serving(answer("200 OK", "audio/wav", b"")).await;
        let error = synthesise(
            &voice(
                ProviderKind::Cartesia,
                &format!("http://{address}"),
                Some(KEY),
            ),
            "Hello.",
        )
        .await
        .expect_err("no audio");
        assert!(error.to_string().contains("no audio at all"), "{error}");
    }

    #[tokio::test]
    async fn an_endpoint_that_is_not_there_names_itself_rather_than_the_credential() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address").to_string();
        drop(listener);
        let error = synthesise(
            &voice(
                ProviderKind::Cartesia,
                &format!("http://{address}"),
                Some(KEY),
            ),
            "Hello.",
        )
        .await
        .expect_err("nothing listening");
        assert!(matches!(error, SpeechError::Unreachable { .. }), "{error}");
        assert!(!error.to_string().contains(KEY), "{error}");
    }
}
