//! The provider's own reason out of a refusal, for whichever capability asked.
//!
//! Every provider call made in this process ends the same two ways: with what was asked for, or with a
//! non-2xx carrying a reason an administrator needs to read. Reading that reason is a property of the
//! *dialect* rather than of the capability — the field a provider names its message in is the same whether
//! the request was for audio or for a flow — so it lives here, with one implementation, rather than once
//! per capability.
//!
//! It moved here from [`crate::ai::speech`] when drafting a flow became the second capability carried out
//! in this process. Nothing about it changed: a copy in the second caller would have been a second place
//! for the credential-scrubbing below to be forgotten, which is exactly the kind of duplicate this
//! codebase refuses.

use crate::ai::providers::{ApiKey, ProviderKind};

/// The longest snippet of an unrecognised refusal body repeated back. Enough to be a clue, bounded so a
/// provider cannot write the console's page for it.
pub(crate) const MAX_SNIPPET: usize = 200;

/// The reason out of a provider's refusal.
///
/// Each kind names the human-readable field differently, and one has two shapes of its own, so every
/// documented field is tried before falling back to a bounded snippet of whatever arrived. The key is
/// scrubbed at the end: an endpoint that echoed the `Authorization` header back would otherwise write the
/// credential into a message, an audit entry or a log line.
pub(crate) fn reason(kind: ProviderKind, body: &[u8], key: Option<&ApiKey>) -> String {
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
            // Its refusals nest the message under `error`, the same shape as the `v1` kind, which is
            // why the two read alike. Reached by a speech call only through a base URL pointed at
            // something unexpected, since this kind does not speak; reached ordinarily by a copilot
            // call, which this kind does serve.
            ProviderKind::Anthropic => &[&["error", "message"], &["message"], &["detail"]],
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
    if cleaned.chars().count() <= MAX_SNIPPET {
        return cleaned;
    }
    let kept: String = cleaned.chars().take(MAX_SNIPPET).collect();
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
