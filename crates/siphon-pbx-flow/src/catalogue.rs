//! What each kind of block is, for a client that builds flows without the editor (the MCP server, an
//! integration): its name, the family the editor files it under, what it does, and which output ports
//! it has; and the variables every call starts with. The web editor keeps its own copy with icons,
//! held to this one by `web/src/flow/catalogue.fixture.json`; the flow contract test holds this one to
//! the model.

use serde::{Serialize, Serializer};

use crate::model::{BlockKind, port, variable};

/// The group the editor files a block under, each with a tint of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    Start,
    Route,
    Prompt,
    People,
    Message,
    /// A block that hands part of the call to a model. Its own family because what these have in common
    /// is not what they do to the call but what they send off the machine, which is the thing an operator
    /// most needs to see at a glance on the canvas.
    VoiceAi,
    End,
}

/// Which output ports a block has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum PortRule {
    /// Always these ports, in this order.
    Fixed { ports: &'static [&'static str] },
    /// One port for each entry of the block's `field` list, named by the entry's `port`, then these.
    PerEntry {
        field: &'static str,
        then: &'static [&'static str],
    },
    /// These ports, and `port` as well while the block's `field` is set.
    Optional {
        ports: &'static [&'static str],
        port: &'static str,
        field: &'static str,
    },
}

/// One kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BlockInfo {
    /// The kind, written as the block's `type` tag.
    #[serde(rename = "type", serialize_with = "type_tag")]
    pub kind: BlockKind,
    pub name: &'static str,
    pub family: Family,
    pub description: &'static str,
    pub ports: PortRule,
}

fn type_tag<S: Serializer>(kind: &BlockKind, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(kind.as_str())
}

const RINGING: PortRule = PortRule::Fixed {
    ports: &[port::NO_ANSWER, port::BUSY, port::UNAVAILABLE],
};

/// The catalogue entry of a kind of block. A new kind of block does not compile until it has one.
pub const fn info(kind: BlockKind) -> BlockInfo {
    let (name, family, description, ports) = match kind {
        BlockKind::Inbound => (
            "Inbound number",
            Family::Start,
            "Where calls to your numbers start.",
            PortRule::Fixed {
                ports: &[port::NEXT],
            },
        ),
        BlockKind::Outbound => (
            "Outbound call",
            Family::Start,
            "Where calls your people place start.",
            PortRule::Fixed {
                ports: &[port::NEXT],
            },
        ),
        BlockKind::Destination => (
            "Destination",
            Family::Route,
            "Branch on where the dialled number goes.",
            PortRule::Fixed {
                ports: &[
                    port::EMERGENCY,
                    port::INTERNAL,
                    port::NATIONAL,
                    port::INTERNATIONAL,
                    port::PREMIUM,
                    port::OTHER,
                ],
            },
        ),
        BlockKind::TimeSchedule => (
            "Time schedule",
            Family::Route,
            "Inside hours, outside hours or a holiday.",
            PortRule::Fixed {
                ports: &[port::INSIDE, port::OUTSIDE, port::HOLIDAY],
            },
        ),
        BlockKind::Override => (
            "Override",
            Family::Route,
            "A switch you flip, such as night service.",
            PortRule::Fixed {
                ports: &[port::NORMAL, port::OVERRIDE],
            },
        ),
        BlockKind::SetOverride => (
            "Set override",
            Family::Route,
            "Flip a switch, such as putting the office into night service.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::FAILED],
            },
        ),
        BlockKind::SetCallHandling => (
            "Set call handling",
            Family::People,
            "Switch do not disturb or call forwarding for the extension that is calling.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::FAILED],
            },
        ),
        BlockKind::SetVariable => (
            "Set variable",
            Family::Route,
            "Remember a value for later in the call.",
            PortRule::Fixed {
                ports: &[port::NEXT],
            },
        ),
        BlockKind::MatchVariable => (
            "Match variable",
            Family::Route,
            "Branch on a variable, such as the caller's number.",
            PortRule::PerEntry {
                field: "cases",
                then: &[port::NO_MATCH],
            },
        ),
        BlockKind::ExtensionStatus => (
            "Extension status",
            Family::Route,
            "Branch on how many people are free.",
            PortRule::Fixed {
                ports: &[
                    port::ALL_AVAILABLE,
                    port::SOME_AVAILABLE,
                    port::NONE_AVAILABLE,
                ],
            },
        ),
        BlockKind::Divert => (
            "Divert",
            Family::Route,
            "Forward the call to an extension or a number outside.",
            RINGING,
        ),
        BlockKind::Announcement => (
            "Announcement",
            Family::Prompt,
            "Play a prompt, then carry on.",
            PortRule::Fixed {
                ports: &[port::NEXT],
            },
        ),
        BlockKind::RemoteAnnouncement => (
            "Remote announcement",
            Family::Prompt,
            "Play audio fetched from an announcement endpoint, then carry on.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::UNAVAILABLE],
            },
        ),
        BlockKind::GoToFlow => (
            "Go to flow",
            Family::Route,
            "Hand the call to another flow, which carries on from its entry.",
            PortRule::Fixed {
                ports: &[port::UNAVAILABLE],
            },
        ),
        BlockKind::IvrMenu => (
            "IVR menu",
            Family::Prompt,
            "Play a menu and branch on the key pressed.",
            PortRule::PerEntry {
                field: "options",
                then: &[port::NO_INPUT, port::INVALID],
            },
        ),
        BlockKind::VoiceBot => (
            "Voice bot",
            Family::VoiceAi,
            "Let the caller talk to a voice bot.",
            PortRule::Fixed {
                ports: &[
                    port::COMPLETED,
                    port::UNAVAILABLE,
                    port::TRANSFERRED,
                    port::QUEUE_FAILOVER,
                ],
            },
        ),
        BlockKind::PrepareVoiceBot => (
            "Prepare bot",
            Family::VoiceAi,
            "Ring the caller while a voice bot gets ready, then carry on.",
            PortRule::Fixed {
                ports: &[
                    port::READY,
                    port::READY_RECORD,
                    port::DIAL,
                    port::DIAL_RECORD,
                    port::UNAVAILABLE,
                ],
            },
        ),
        BlockKind::VoiceMenu => (
            "Spoken menu",
            Family::VoiceAi,
            "Ask what the caller wants in words, and route on one of the options you list.",
            PortRule::PerEntry {
                field: "options",
                then: &[
                    port::NO_MATCH,
                    port::UNAVAILABLE,
                    port::TRANSFERRED,
                    port::QUEUE_FAILOVER,
                ],
            },
        ),
        BlockKind::PickUp => (
            "Pick up",
            Family::People,
            "Take over a call ringing somewhere else.",
            PortRule::Fixed {
                ports: &[port::NOTHING_RINGING, port::FAILED],
            },
        ),
        BlockKind::RingExtension => (
            "Ring extension",
            Family::People,
            "Ring one person.",
            RINGING,
        ),
        BlockKind::RingGroup => (
            "Ring group",
            Family::People,
            "Ring several people, together or in turn.",
            RINGING,
        ),
        BlockKind::Queue => (
            "Queue",
            Family::People,
            "Wait in line for the next free agent.",
            PortRule::Optional {
                ports: &[port::FAILOVER],
                port: port::BREAKOUT,
                field: "breakout_key",
            },
        ),
        BlockKind::DialOut => (
            "Dial out",
            Family::People,
            "Place the call out through a trunk, or to a WhatsApp user.",
            PortRule::Fixed {
                ports: &[port::NO_ANSWER, port::BUSY, port::REJECTED, port::NO_ROUTE],
            },
        ),
        BlockKind::Transcribe => (
            "Transcribe",
            Family::VoiceAi,
            "Transcribe the call, and optionally summarise it.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::FAILED],
            },
        ),
        BlockKind::Listen => (
            "Listen",
            Family::VoiceAi,
            "Stream a live copy of the call's audio to the organisation's own listener, which can bring a voice bot into the call.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::FAILED],
            },
        ),
        BlockKind::Translate => (
            "Translate",
            Family::VoiceAi,
            "Translate the call between the caller and whoever answers.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::FAILED],
            },
        ),
        // [`Family::Message`] rather than [`Family::VoiceAi`]: what that family has in common is not
        // what a block does to the call but that it sends part of it off the machine. A recording is
        // kept here and goes nowhere, so it belongs beside voicemail — the other block whose output is
        // audio an organisation keeps.
        BlockKind::RecordCall => (
            "Record",
            Family::Message,
            "Record the call, and tell the parties first if you like.",
            PortRule::Fixed {
                ports: &[port::NEXT, port::FAILED],
            },
        ),
        BlockKind::Voicemail => (
            "Voicemail",
            Family::Message,
            "Let the caller leave a message.",
            PortRule::Fixed { ports: &[] },
        ),
        BlockKind::Reject => (
            "Reject",
            Family::End,
            "Refuse the call and say why.",
            PortRule::Fixed { ports: &[] },
        ),
        BlockKind::HangUp => (
            "Hang up",
            Family::End,
            "End the call.",
            PortRule::Fixed { ports: &[] },
        ),
    };
    BlockInfo {
        kind,
        name,
        family,
        description,
        ports,
    }
}

/// Every kind of block, in the order the editor lists them.
pub const CATALOGUE: [BlockInfo; BlockKind::ALL.len()] = {
    let mut entries = [info(BlockKind::HangUp); BlockKind::ALL.len()];
    let mut index = 0;
    while index < BlockKind::ALL.len() {
        entries[index] = info(BlockKind::ALL[index]);
        index += 1;
    }
    entries
};

/// A variable every call starts with. A flow reads it, to match on or to copy into a variable of its
/// own, but cannot set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CallVariable {
    pub name: &'static str,
    pub description: &'static str,
}

/// The call's own variables, in the order the editor lists them. The flow contract test fails when
/// [`variable`] declares one this does not list.
pub const CALL_VARIABLES: [CallVariable; 8] = [
    CallVariable {
        name: variable::CALLER_NUMBER,
        description: "The caller's number in E.164 (+ and the country code) where it reads as one, otherwise as delivered.",
    },
    CallVariable {
        name: variable::CALLER_DELIVERED,
        description: "The caller's number exactly as the call delivered it.",
    },
    CallVariable {
        name: variable::CALLER_NATIONAL,
        description: "The caller's number in national form, for a caller in the organisation's own country.",
    },
    CallVariable {
        name: variable::CALLER_NAME,
        description: "The caller's display name, if they sent one.",
    },
    CallVariable {
        name: variable::DIALLED_NUMBER,
        description: "The number the caller dialled.",
    },
    CallVariable {
        name: variable::DIALLED_DESTINATION,
        description: "Where the dialled number goes, once a Destination block has read it.",
    },
    CallVariable {
        name: variable::DIALLED_E164,
        description: "The dialled number in E.164, once a Destination block has read it.",
    },
    CallVariable {
        name: variable::PREPARED_NUMBER,
        description: "The number a voice bot gave a Prepare bot block to dial, instead of taking the call.",
    },
];
