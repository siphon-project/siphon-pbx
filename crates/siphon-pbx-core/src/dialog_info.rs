//! The dialog state of an extension, and the RFC 4235 document a watching phone is sent.
//!
//! This is what lights a busy lamp: a phone subscribes to the `dialog` event package for one of the
//! organisation's extensions and is told, as that extension's dialogs come and go, whether it is idle,
//! ringing or in a call. One implementation of the body serves the first NOTIFY and every later one, so
//! a lamp cannot be right on a refresh and wrong on a change.
//!
//! **Where the state comes from.** Every state here is one siphon-sip observed on the wire and pushed
//! over the control plane as a `DialogStateChanged` application-level event; nothing is inferred from a
//! call's shape on this side. That matters for a ring group, where each member has a dialog of its own
//! and the one that answers has to be told apart from the ones that were cancelled — a controller
//! watching only its own dial outcome sees one result for the whole fork and could not say which phone
//! is which.
//!
//! **An idle extension is a document with no dialogs in it**, not an absent document. That is what puts
//! a lamp out, so it has to be rendered rather than skipped.

use std::fmt::Write as _;

/// The body type of an RFC 4235 document, as the `Content-Type` of the NOTIFY carrying it.
pub const CONTENT_TYPE: &str = "application/dialog-info+xml";

/// The event package this serves (RFC 4235 section 5), as it appears in `Event` and `Allow-Events`.
pub const EVENT_PACKAGE: &str = "dialog";

/// Where an extension's dialog is in its life (RFC 4235 section 3.7.1).
///
/// A lamp reads these as dark (no dialog at all), ringing (`Early`) and busy (`Confirmed`); `Trying` and
/// `Proceeding` are earlier still and a phone generally shows them as ringing too. They are carried
/// rather than collapsed because the document is what the package defines, not what one phone happens to
/// use, and because collapsing them here would make this module lossy for the call log and for any
/// later feature (directed pickup) that wants to tell "not yet alerting" from "alerting".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogState {
    /// A request has been sent and nothing has come back yet.
    Trying,
    /// A provisional response arrived that does not mean alerting.
    Proceeding,
    /// Alerting: the phone is ringing.
    Early,
    /// Answered: the extension is in a call.
    Confirmed,
    /// Over. Reported once and then forgotten, so a lamp goes out exactly once.
    Terminated,
}

impl DialogState {
    /// The token RFC 4235 uses in the `<state>` element.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trying => "trying",
            Self::Proceeding => "proceeding",
            Self::Early => "early",
            Self::Confirmed => "confirmed",
            Self::Terminated => "terminated",
        }
    }

    /// The state named by the control plane's own token, or `None` for one this release does not know.
    ///
    /// Unknown rather than defaulted: a state we cannot place must not be shown as a call, and must not
    /// be shown as idle either — the caller drops the report and says so, which leaves the lamp as it
    /// was instead of inventing a transition.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "trying" => Some(Self::Trying),
            "proceeding" => Some(Self::Proceeding),
            "early" => Some(Self::Early),
            "confirmed" => Some(Self::Confirmed),
            "terminated" => Some(Self::Terminated),
            _ => None,
        }
    }
}

/// Which end of the call the watched extension is (RFC 4235 section 3.7.1).
///
/// This is what makes a lamp say "ringing for me" rather than "ringing somewhere", and it is what a
/// directed pickup would key on, so it is carried from the event rather than guessed from the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogDirection {
    /// The extension placed the call.
    Initiator,
    /// The extension is being called.
    Recipient,
}

impl DialogDirection {
    /// The token RFC 4235 uses in the `direction` attribute.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initiator => "initiator",
            Self::Recipient => "recipient",
        }
    }

    /// The direction named by the control plane's own token, or `None` for one this release does not
    /// know. Unknown rather than defaulted, for the reason [`DialogState::parse`] gives: guessing here
    /// would light "ringing for me" on a call that is ringing somebody else.
    pub fn parse(token: &str) -> Option<Self> {
        match token {
            "initiator" => Some(Self::Initiator),
            "recipient" => Some(Self::Recipient),
            _ => None,
        }
    }
}

/// A party of the call, as the watched extension's own leg presented it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DialogIdentity {
    /// The party's URI.
    pub uri: String,
    /// Its display name, when the leg carried one.
    pub display_name: Option<String>,
}

/// One dialog of the watched extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    /// The notifier's id for this dialog, stable for its life (RFC 4235 section 4.1 requires one).
    /// siphon-sip's leg id, which is already stable and unique for exactly this span.
    pub id: String,
    /// The SIP `Call-ID` of the extension's own dialog.
    pub call_id: String,
    /// The extension's own tag, absent until the call it is being offered has been answered far enough
    /// for its first tagged response to exist.
    pub local_tag: Option<String>,
    /// The other end's tag, absent until it has sent one.
    pub remote_tag: Option<String>,
    /// Whether the extension placed the call or is being called.
    pub direction: DialogDirection,
    /// Where the dialog is in its life.
    pub state: DialogState,
    /// The party at the other end, as presented on the extension's leg.
    pub remote: DialogIdentity,
}

/// The RFC 4235 document for `entity` holding `dialogs`, at `version`.
///
/// Always `state="full"`: every document is the whole of what the extension has, so a subscriber that
/// missed one is right again on the next, and nothing has to be reconciled across notifications. The
/// cost is a few hundred bytes a lamp would otherwise not re-read, which is the right trade for a light
/// that must not be stuck on.
///
/// `version` has to rise by one per NOTIFY *within a subscription* (RFC 4235 section 4.1), which is why
/// it is an argument here and counted by the subscription rather than by this function or by the
/// extension: two phones watching one extension are two subscriptions, each with its own sequence, and a
/// phone uses the number to spot a notification that arrived out of order.
pub fn document(entity: &str, version: u64, dialogs: &[Dialog]) -> String {
    let mut body = String::with_capacity(256 + dialogs.len() * 320);
    body.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    // The namespace is what makes this a dialog-info document rather than well-formed XML that happens
    // to use the same element names, so it is not optional.
    let _ = writeln!(
        body,
        "<dialog-info xmlns=\"urn:ietf:params:xml:ns:dialog-info\" \
         version=\"{version}\" state=\"full\" entity=\"{}\">",
        escape(entity)
    );
    for dialog in dialogs {
        let _ = write!(body, "  <dialog id=\"{}\"", escape(&dialog.id));
        let _ = write!(body, " call-id=\"{}\"", escape(&dialog.call_id));
        // Omitted rather than written empty while unknown: `local-tag=""` is a claim that the tag is the
        // empty string, which would make a subscriber correlating on tags match the wrong dialog.
        if let Some(tag) = &dialog.local_tag {
            let _ = write!(body, " local-tag=\"{}\"", escape(tag));
        }
        if let Some(tag) = &dialog.remote_tag {
            let _ = write!(body, " remote-tag=\"{}\"", escape(tag));
        }
        let _ = writeln!(body, " direction=\"{}\">", dialog.direction.as_str());
        let _ = writeln!(body, "    <state>{}</state>", dialog.state.as_str());
        // The watched extension itself, so a subscriber knows whose dialog this is without re-reading
        // the entity, and a later directed pickup has the leg's own identity to act on.
        let _ = write!(
            body,
            "    <local>\n      <identity>{}</identity>\n    </local>\n",
            escape(entity)
        );
        if !dialog.remote.uri.is_empty() {
            body.push_str("    <remote>\n      <identity");
            if let Some(name) = &dialog.remote.display_name {
                let _ = write!(body, " display=\"{}\"", escape(name));
            }
            let _ = write!(
                body,
                ">{}</identity>\n    </remote>\n",
                escape(&dialog.remote.uri)
            );
        }
        body.push_str("  </dialog>\n");
    }
    body.push_str("</dialog-info>\n");
    body
}

/// XML-escape text for either an element body or a double-quoted attribute value.
///
/// One escaper for both positions, escaping the full five rather than the three a body strictly needs:
/// a display name is the one field here that carries whatever a carrier sent, and `"` inside an
/// attribute ends it early, which turns a caller's name into malformed XML a phone discards. `'` is
/// escaped too so the output is safe if an attribute is ever single-quoted.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ringing() -> Dialog {
        Dialog {
            id: "leg-7a1c".to_owned(),
            call_id: "b2b-9f21@siphon.invalid".to_owned(),
            local_tag: None,
            remote_tag: Some("551cd3".to_owned()),
            direction: DialogDirection::Recipient,
            state: DialogState::Early,
            remote: DialogIdentity {
                uri: "sip:+15550199@carrier.example.test".to_owned(),
                display_name: Some("Reception".to_owned()),
            },
        }
    }

    #[test]
    fn an_idle_extension_is_a_document_with_no_dialogs_rather_than_no_document() {
        // This is what puts a lamp out. An absent body would leave the light as it was, which is the
        // failure a watcher cannot recover from without re-subscribing.
        let body = document("sip:201@pbx.example.test", 4, &[]);
        assert!(body.contains("entity=\"sip:201@pbx.example.test\""));
        assert!(body.contains("version=\"4\""));
        assert!(body.contains("state=\"full\""));
        assert!(!body.contains("<dialog "), "no dialog element: {body}");
        assert!(body.trim_end().ends_with("</dialog-info>"));
    }

    #[test]
    fn a_tag_that_is_not_known_yet_is_left_out_rather_than_written_empty() {
        // A phone ringing has no tag of its own until its first tagged response. `local-tag=""` would
        // claim the tag is the empty string, and a subscriber correlating on tags would match the wrong
        // dialog.
        let body = document("sip:201@pbx.example.test", 1, &[ringing()]);
        assert!(!body.contains("local-tag"), "no local-tag at all: {body}");
        assert!(body.contains("remote-tag=\"551cd3\""));
    }

    #[test]
    fn the_direction_and_the_state_are_the_tokens_rfc_4235_defines() {
        let mut placed = ringing();
        placed.direction = DialogDirection::Initiator;
        placed.state = DialogState::Confirmed;
        let body = document("sip:201@pbx.example.test", 2, &[placed]);
        assert!(body.contains("direction=\"initiator\""));
        assert!(body.contains("<state>confirmed</state>"));

        let body = document("sip:201@pbx.example.test", 3, &[ringing()]);
        assert!(body.contains("direction=\"recipient\""));
        assert!(body.contains("<state>early</state>"));
    }

    #[test]
    fn a_callers_name_with_xml_in_it_is_escaped_rather_than_breaking_the_document() {
        // The one field here that carries whatever a carrier sent. Unescaped, `&` alone makes the
        // document malformed and a phone discards it — the lamp then stays as it was with nothing to say
        // why. An unterminated attribute from a `"` is worse: it changes which element the parser thinks
        // it is in.
        let mut nasty = ringing();
        nasty.remote.display_name = Some("Sales & \"Support\" <ops>".to_owned());
        nasty.remote.uri = "sip:+15550100@carrier.example.test".to_owned();
        let body = document("sip:201@pbx.example.test", 1, &[nasty]);
        assert!(body.contains("display=\"Sales &amp; &quot;Support&quot; &lt;ops&gt;\""));
        assert!(!body.contains("Sales & \""), "nothing raw survived: {body}");
    }

    #[test]
    fn every_state_and_direction_round_trips_through_its_own_token() {
        for state in [
            DialogState::Trying,
            DialogState::Proceeding,
            DialogState::Early,
            DialogState::Confirmed,
            DialogState::Terminated,
        ] {
            assert_eq!(DialogState::parse(state.as_str()), Some(state));
        }
        for direction in [DialogDirection::Initiator, DialogDirection::Recipient] {
            assert_eq!(DialogDirection::parse(direction.as_str()), Some(direction));
        }
    }

    #[test]
    fn a_state_or_direction_this_release_does_not_know_is_refused_rather_than_defaulted() {
        // Defaulting would be the worse failure: an unknown state read as idle puts a lamp out on a
        // live call, and read as confirmed leaves it lit on an idle phone. The caller drops the report.
        assert_eq!(DialogState::parse("rejected"), None);
        assert_eq!(DialogState::parse(""), None);
        assert_eq!(DialogDirection::parse("caller"), None);
        assert_eq!(DialogDirection::parse(""), None);
    }

    #[test]
    fn a_remote_party_with_no_uri_leaves_the_element_out_instead_of_writing_an_empty_identity() {
        let mut anonymous = ringing();
        anonymous.remote = DialogIdentity::default();
        let body = document("sip:201@pbx.example.test", 1, &[anonymous]);
        assert!(!body.contains("<remote>"), "no empty remote: {body}");
        // The dialog itself is still reported: the lamp has to light even when nobody is named.
        assert!(body.contains("<state>early</state>"));
    }

    #[test]
    fn two_dialogs_of_one_extension_are_both_reported() {
        // A phone with a call on hold and another ringing. A document naming one of them would put half
        // a lamp out.
        let mut second = ringing();
        second.id = "leg-002".to_owned();
        second.call_id = "b2b-0002@siphon.invalid".to_owned();
        second.state = DialogState::Confirmed;
        let body = document("sip:201@pbx.example.test", 9, &[ringing(), second]);
        assert_eq!(body.matches("<dialog ").count(), 2, "{body}");
        assert!(body.contains("id=\"leg-7a1c\""));
        assert!(body.contains("id=\"leg-002\""));
        assert!(body.contains("<state>early</state>"));
        assert!(body.contains("<state>confirmed</state>"));
    }
}
