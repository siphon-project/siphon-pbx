//! What a voice bot may read about the destinations its block lets it transfer to: whether each can be
//! reached right now, and nothing else.
//!
//! **Only what the bot could already transfer to.** The list is the organisation's transfer destinations
//! narrowed to the voice block's own subset, exactly as a transfer request is checked
//! (`siphon_pbx_control::bot_transfer::authorise`), so asking reveals no destination the bot could not name.
//! **No phone, registration address or caller data** is carried: an extension is available, busy or
//! unavailable; a ring group is a count of members available out of its size; a number is `unknown`; a queue
//! is counts and durations.
//!
//! **One answer everywhere.** An extension's state is [`crate::directory::live_extension_states`], the same
//! read the directory an Extension status flow block runs against is built from, so a bot and a flow cannot
//! disagree about whether 201 is free.
//!
//! This is the pure half: given the states and the queue lines, which are read elsewhere (the cluster-wide
//! ones need the HTTP API), it says what each destination reads as.

use std::collections::BTreeMap;

use serde::Serialize;
use siphon_pbx_flow::directory::ExtensionState;
use siphon_pbx_flow::ids::{QueueId, TransferDestinationName};
use siphon_pbx_flow::queue::QueueSettings;

use crate::directory::LiveExtensionStates;
use crate::queue_lines::QueueLine;
use crate::transfer_destinations::{TransferDestination, TransferTarget};

/// What a number reads as: the PBX cannot know whether an outside party can take a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NumberState {
    Unknown,
}

/// How one destination reads right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reading {
    /// One extension.
    Extension { state: ExtensionState },
    /// A ring of extensions: how many are available now, of how many.
    RingGroup { available: u32, size: u32 },
    /// A number outside.
    Number { state: NumberState },
    /// A queue, across every node of the cluster that runs it.
    Queue {
        /// Callers in line.
        waiting: u32,
        /// Members who are free to take a call now.
        agents_available: u32,
        /// How long the caller who has waited longest has waited.
        longest_wait_secs: u64,
        /// An estimate of how long a caller joining now would wait. Always `null` for now: the queue does
        /// not estimate one yet, and a made-up number would be worse than none.
        expected_wait_secs: Option<u64>,
    },
}

/// One destination and how it reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DestinationReading {
    pub name: TransferDestinationName,
    #[serde(flatten)]
    pub reading: Reading,
}

/// A queue's settings and its line, cluster-wide.
#[derive(Debug, Clone)]
pub struct QueueInput {
    pub settings: QueueSettings,
    pub line: QueueLine,
    /// How many of the queue's voice bot agents could take a call now: the organisation still has the bot
    /// and it holds fewer calls than its maximum. See [`bot_agents_with_room`].
    pub bot_agents_available: u32,
}

/// How many of `settings`' voice bot agents could take a call now, given the bots the organisation has and
/// how many calls each holds in whichever flow or queue (the one count a bot's maximum is judged by).
pub fn bot_agents_with_room(
    settings: &QueueSettings,
    existing: &std::collections::BTreeSet<siphon_pbx_flow::ids::VoiceBotId>,
    calls: &BTreeMap<siphon_pbx_flow::ids::VoiceBotId, u32>,
) -> u32 {
    count(
        settings
            .members
            .iter()
            .filter_map(|member| {
                let bot = member.agent.bot()?;
                let held = calls.get(bot).copied().unwrap_or(0);
                (existing.contains(bot) && member.max_concurrent.is_none_or(|most| held < most))
                    .then_some(())
            })
            .count(),
    )
}

/// How each of `listed` reads, those `allowed` names only (every one for `None`, as a voice block with no
/// subset says), in the organisation's order.
///
/// A queue destination whose queue is not in `queues` is left out and said so, rather than shown as an empty
/// line that nobody is in.
pub fn read(
    listed: &[TransferDestination],
    allowed: Option<&[TransferDestinationName]>,
    extensions: &LiveExtensionStates,
    queues: &BTreeMap<QueueId, QueueInput>,
) -> Vec<DestinationReading> {
    let mut readings = Vec::new();
    for destination in listed
        .iter()
        .filter(|destination| allowed.is_none_or(|names| names.contains(&destination.name)))
    {
        let reading = match &destination.target {
            TransferTarget::Extension(extension) => Reading::Extension {
                state: extensions.state_of(extension),
            },
            TransferTarget::RingGroup(members) => Reading::RingGroup {
                available: count(
                    members
                        .iter()
                        .filter(|member| extensions.state_of(member) == ExtensionState::Available)
                        .count(),
                ),
                size: count(members.len()),
            },
            TransferTarget::Number(_) => Reading::Number {
                state: NumberState::Unknown,
            },
            TransferTarget::Queue(queue) => {
                let Some(input) = queues.get(queue) else {
                    tracing::error!(
                        destination = destination.name.as_str(),
                        queue = queue.as_str(),
                        "a transfer destination names a queue that could not be read; leaving it out of \
                         what the voice bot is told"
                    );
                    continue;
                };
                Reading::Queue {
                    waiting: input.line.waiting,
                    // The engine's own reading of who is free: a member who is not dynamic (a dynamic
                    // member is free only while logged in, and nothing in the live directory carries a
                    // login yet) and whose extension is available. A member on a call or wrapping up
                    // anywhere in the cluster is busy, which is why this reads the cluster-wide states.
                    agents_available: count(
                        input
                            .settings
                            .members
                            .iter()
                            .filter(|member| !member.dynamic)
                            .filter_map(|member| member.agent.extension())
                            .filter(|extension| {
                                extensions.state_of(extension) == ExtensionState::Available
                            })
                            .count(),
                    )
                    .saturating_add(input.bot_agents_available),
                    longest_wait_secs: input.line.longest_wait_secs,
                    expected_wait_secs: None,
                }
            }
        };
        readings.push(DestinationReading {
            name: destination.name.clone(),
            reading,
        });
    }
    readings
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer_destinations::TransferMode;
    use serde_json::json;
    use siphon_pbx_flow::ids::ExtensionId;
    use siphon_pbx_flow::queue::{QueueMember, QueueStrategy};

    fn destination(name: &str, target: TransferTarget) -> TransferDestination {
        TransferDestination {
            name: TransferDestinationName::new(name),
            description: "somewhere".to_owned(),
            target,
            modes: vec![TransferMode::Cold],
            caller_id: None,
            breakout_key: None,
        }
    }

    fn states(states: &[(&str, ExtensionState)]) -> LiveExtensionStates {
        LiveExtensionStates::of(
            states
                .iter()
                .map(|(extension, state)| (ExtensionId::from(*extension), *state)),
        )
    }

    fn queue(members: &[(&str, bool)]) -> QueueSettings {
        QueueSettings {
            name: "Sales".to_owned(),
            strategy: QueueStrategy::RingAll,
            max_wait_secs: 60,
            join_when_empty: true,
            leave_when_empty: false,
            hold_music: None,
            announcements: None,
            agent_ring_secs: 20,
            agent_retry_secs: 5,
            wrap_up_secs: 15,
            members: members
                .iter()
                .map(|(extension, dynamic)| QueueMember {
                    dynamic: *dynamic,
                    ..QueueMember::extension(ExtensionId::from(*extension), 1)
                })
                .collect(),
        }
    }

    fn listed() -> Vec<TransferDestination> {
        vec![
            destination("desk", TransferTarget::Extension(ExtensionId::from("201"))),
            destination(
                "team",
                TransferTarget::RingGroup(vec![
                    ExtensionId::from("201"),
                    ExtensionId::from("202"),
                    ExtensionId::from("203"),
                ]),
            ),
            destination("mobile", TransferTarget::Number("+15550142".to_owned())),
            destination("sales", TransferTarget::Queue(QueueId::from("sales"))),
        ]
    }

    fn live() -> LiveExtensionStates {
        states(&[
            ("201", ExtensionState::Busy),
            ("202", ExtensionState::Available),
            ("203", ExtensionState::Available),
            ("204", ExtensionState::Available),
        ])
    }

    fn queues() -> BTreeMap<QueueId, QueueInput> {
        BTreeMap::from([(
            QueueId::from("sales"),
            QueueInput {
                // 201 is busy, 202 and 204 are free, 203 is dynamic and so not logged in, 205 is not
                // registered at all.
                settings: queue(&[
                    ("201", false),
                    ("202", false),
                    ("203", true),
                    ("204", false),
                    ("205", false),
                ]),
                line: QueueLine {
                    waiting: 3,
                    longest_wait_secs: 42,
                },
                bot_agents_available: 0,
            },
        )])
    }

    #[test]
    fn a_queue_counts_a_voice_bot_agent_with_room_beside_its_free_phones() {
        use siphon_pbx_flow::ids::VoiceBotId;
        let mut settings = queue(&[("202", false)]);
        settings.members.push(QueueMember::bot("bot-a", 1, Some(2)));
        settings.members.push(QueueMember::bot("bot-b", 1, Some(1)));
        settings.members.push(QueueMember::bot("bot-gone", 1, None));
        let existing = std::collections::BTreeSet::from([
            VoiceBotId::from("bot-a"),
            VoiceBotId::from("bot-b"),
        ]);
        // bot-a holds one of two, bot-b is at its one, and bot-gone is no longer the organisation's.
        let calls = BTreeMap::from([
            (VoiceBotId::from("bot-a"), 1),
            (VoiceBotId::from("bot-b"), 1),
        ]);
        assert_eq!(bot_agents_with_room(&settings, &existing, &calls), 1);
        // The control: with bot-b's call gone it has room too.
        assert_eq!(
            bot_agents_with_room(&settings, &existing, &BTreeMap::new()),
            2
        );
        let input = QueueInput {
            settings,
            line: QueueLine {
                waiting: 0,
                longest_wait_secs: 0,
            },
            bot_agents_available: 1,
        };
        let readings = read(
            &[destination(
                "sales",
                TransferTarget::Queue(QueueId::from("sales")),
            )],
            None,
            &live(),
            &BTreeMap::from([(QueueId::from("sales"), input)]),
        );
        assert_eq!(
            serde_json::to_value(&readings).expect("serialises")[0]["agents_available"],
            2,
            "one free phone and one bot with room"
        );
    }

    #[test]
    fn each_kind_of_destination_reads_as_its_own_state() {
        let readings = read(&listed(), None, &live(), &queues());
        assert_eq!(
            serde_json::to_value(&readings).expect("serialises"),
            json!([
                {"name": "desk", "kind": "extension", "state": "busy"},
                {"name": "team", "kind": "ring_group", "available": 2, "size": 3},
                {"name": "mobile", "kind": "number", "state": "unknown"},
                {"name": "sales", "kind": "queue", "waiting": 3, "agents_available": 2,
                 "longest_wait_secs": 42, "expected_wait_secs": null}
            ])
        );
    }

    #[test]
    fn an_extension_that_is_not_registered_is_unavailable_and_a_free_one_is_available() {
        let readings = read(
            &[
                destination("away", TransferTarget::Extension(ExtensionId::from("299"))),
                destination("free", TransferTarget::Extension(ExtensionId::from("202"))),
            ],
            None,
            &live(),
            &BTreeMap::new(),
        );
        assert_eq!(
            readings[0].reading,
            Reading::Extension {
                state: ExtensionState::Unavailable
            }
        );
        assert_eq!(
            readings[1].reading,
            Reading::Extension {
                state: ExtensionState::Available
            }
        );
    }

    #[test]
    fn only_the_destinations_the_block_allows_are_read() {
        let allowed = [TransferDestinationName::new("mobile")];
        let readings = read(&listed(), Some(&allowed), &live(), &queues());
        let names: Vec<&str> = readings
            .iter()
            .map(|reading| reading.name.as_str())
            .collect();
        assert_eq!(names, vec!["mobile"]);
        // The control: with no subset every destination is read, so the narrowing is what left them out.
        assert_eq!(read(&listed(), None, &live(), &queues()).len(), 4);
        // A block that narrows to nothing reads nothing.
        assert!(read(&listed(), Some(&[]), &live(), &queues()).is_empty());
    }

    #[test]
    fn a_queue_that_could_not_be_read_is_left_out_not_shown_empty() {
        let readings = read(&listed(), None, &live(), &BTreeMap::new());
        let names: Vec<&str> = readings
            .iter()
            .map(|reading| reading.name.as_str())
            .collect();
        assert_eq!(names, vec!["desk", "team", "mobile"]);
    }

    #[test]
    fn nothing_read_carries_a_number_or_an_address() {
        let text =
            serde_json::to_string(&read(&listed(), None, &live(), &queues())).expect("serialises");
        for leaked in ["5550142", "201", "202", "sip:", "contact"] {
            assert!(!text.contains(leaked), "{leaked} leaked into {text}");
        }
    }
}
