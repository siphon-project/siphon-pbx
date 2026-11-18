//! Typed identifiers.
//!
//! Every reference inside a flow is a string on the wire (the editor and the API speak JSON), but a
//! distinct type in Rust, so a prompt id can never be passed where an extension id is expected.

use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wrap a string as this identifier.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The identifier as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }
    };
}

string_id!(
    /// A node within one flow. Unique inside that flow, chosen by the editor.
    NodeId
);
string_id!(
    /// An output port of a block: `"next"`, `"inside"`, an IVR option's own id, ...
    PortId
);
string_id!(
    /// One of the organisation's transfer destinations, by the name a voice bot is told and chooses. The
    /// name is the organisation's, unique within it; where it leads is never part of a flow.
    TransferDestinationName
);
string_id!(
    /// An extension in the PBX directory.
    ExtensionId
);
string_id!(
    /// An audio prompt in the announcement library.
    PromptId
);
string_id!(
    /// A voicemail box.
    MailboxId
);
string_id!(
    /// A time schedule (opening hours plus holidays), shared between flows.
    ScheduleId
);
string_id!(
    /// A manual override toggle (a "night mode" switch), flipped by a feature code or from the UI.
    ToggleId
);
string_id!(
    /// A call queue, shared between flows.
    QueueId
);

string_id!(
    /// A flow of the organisation, as its storage knows it. A go-to-flow block names the flow it hands the
    /// call to by this, so renaming a flow leaves every flow that hands calls to it pointing at it.
    FlowId
);

string_id!(
    /// A trunk to a carrier, as the organisation's storage knows it. The flow only ever names one;
    /// how it connects is the adapter's business.
    TrunkId
);

string_id!(
    /// A voice bot of the organisation, as its storage knows it. The flow names which bot it wants;
    /// where that bot is, and what it proves itself with, is the adapter's business.
    VoiceBotId
);

string_id!(
    /// An announcement endpoint of the organisation: the HTTPS address a remote announcement asks for
    /// its audio. The flow names which endpoint it wants; where it is, and the token it is asked with,
    /// is the adapter's business.
    AnnouncementEndpointId
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_as_the_bare_string() {
        assert_eq!(NodeId::new("n1").to_string(), "n1");
        assert_eq!(ExtensionId::from("204").as_str(), "204");
    }

    #[test]
    fn serializes_transparently_as_a_json_string() {
        let json = serde_json::to_string(&PromptId::from("main-menu")).expect("serialize");
        assert_eq!(json, "\"main-menu\"");
        let back: PromptId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, PromptId::from("main-menu"));
    }

    #[test]
    fn different_id_types_with_the_same_text_are_still_equal_within_their_type() {
        assert_eq!(MailboxId::new("general"), MailboxId::from("general"));
        assert_ne!(ScheduleId::new("a"), ScheduleId::new("b"));
    }
}
