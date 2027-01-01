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
//! **One answer everywhere.** Every state is read from the directory a call runs against
//! ([`crate::directory::load_with_live_states`]): an extension as the queue judges its agents
//! ([`siphon_pbx_flow::queue::agent_state`]: one that rings in Teams or through an app is reachable although
//! no phone of theirs is registered, and busy when the cluster has it on a call), and a queue's agents as
//! [`siphon_pbx_flow::queue::member_available`] and [`siphon_pbx_flow::queue::member_state`] judge them for
//! the queue status. So a bot, a flow and a wallboard cannot disagree about whether 201 is free, on
//! do-not-disturb or on a break.
//!
//! This is the pure half: given the directory and the queue lines, which are read elsewhere (the cluster-wide
//! ones need the HTTP API), it says what each destination reads as.

use std::collections::BTreeMap;

use serde::Serialize;
use siphon_pbx_flow::directory::{Directory, ExtensionState};
use siphon_pbx_flow::ids::{QueueId, TransferDestinationName};
use siphon_pbx_flow::queue::{QueueSettings, agent_state, member_available, member_state};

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
        /// Members who are there: logged in and not away, whatever they are doing (on a call, being offered
        /// one, wrapping up, or free). Those the queue status counts as anything but `away` and `logged_out`.
        /// `agents_available` of 0 with `agents_present` above 0 is a queue where everybody is busy; both 0
        /// is one where nobody is there.
        agents_present: u32,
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
}

/// How each of `listed` reads, those `allowed` names only (every one for `None`, as a voice block with no
/// subset says), in the organisation's order.
///
/// A queue destination whose queue is not in `queues` is left out and said so, rather than shown as an empty
/// line that nobody is in.
pub fn read(
    listed: &[TransferDestination],
    allowed: Option<&[TransferDestinationName]>,
    directory: &dyn Directory,
    queues: &BTreeMap<QueueId, QueueInput>,
) -> Vec<DestinationReading> {
    let mut readings = Vec::new();
    for destination in listed
        .iter()
        .filter(|destination| allowed.is_none_or(|names| names.contains(&destination.name)))
    {
        let reading = match &destination.target {
            TransferTarget::Extension(extension) => Reading::Extension {
                state: agent_state(directory, extension),
            },
            TransferTarget::RingGroup(members) => Reading::RingGroup {
                available: count(
                    members
                        .iter()
                        .filter(|member| {
                            agent_state(directory, member) == ExtensionState::Available
                        })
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
                    // The one reading of who is free that the queue status gives too: logged in if they log
                    // in at all, not on a break, not on do-not-disturb, and free anywhere in the cluster (the
                    // directory carries the cluster-wide states); a voice bot the organisation has, with room.
                    agents_available: count(
                        input
                            .settings
                            .members
                            .iter()
                            .filter(|member| member_available(queue, member, directory))
                            .count(),
                    ),
                    agents_present: count(
                        input
                            .settings
                            .members
                            .iter()
                            .filter(|member| {
                                member_state(queue, member, directory, None).is_present()
                            })
                            .count(),
                    ),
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
    use siphon_pbx_flow::directory::StaticDirectory;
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

    /// 201 is on a call, 202 to 204 are registered and free, 205 is not registered.
    fn live() -> StaticDirectory {
        StaticDirectory::new()
            .with_extension_state("201", ExtensionState::Busy)
            .with_extension_state("202", ExtensionState::Available)
            .with_extension_state("203", ExtensionState::Available)
            .with_extension_state("204", ExtensionState::Available)
    }

    fn queues() -> BTreeMap<QueueId, QueueInput> {
        BTreeMap::from([(
            QueueId::from("sales"),
            QueueInput {
                // 201 is busy, 202 and 204 are free, 203 logs in and has not, 205 is not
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
            },
        )])
    }

    #[test]
    fn a_queue_counts_a_voice_bot_agent_with_room_beside_its_free_phones() {
        let mut settings = queue(&[("202", false)]);
        settings.members.push(QueueMember::bot("bot-a", 1, Some(2)));
        settings.members.push(QueueMember::bot("bot-b", 1, Some(1)));
        settings.members.push(QueueMember::bot("bot-gone", 1, None));
        let sales = || {
            BTreeMap::from([(
                QueueId::from("sales"),
                QueueInput {
                    settings: settings.clone(),
                    line: QueueLine {
                        waiting: 0,
                        longest_wait_secs: 0,
                    },
                },
            )])
        };
        let available = |directory: &StaticDirectory| {
            let readings = read(
                &[destination(
                    "sales",
                    TransferTarget::Queue(QueueId::from("sales")),
                )],
                None,
                directory,
                &sales(),
            );
            serde_json::to_value(&readings).expect("serialises")[0]["agents_available"].clone()
        };
        // bot-a holds one of two, bot-b is at its one, and bot-gone is no longer the organisation's.
        let bots = live()
            .with_voice_bot("bot-a")
            .with_voice_bot("bot-b")
            .with_bot_active_calls("bot-a", 1);
        assert_eq!(
            available(&bots.clone().with_bot_active_calls("bot-b", 1)),
            2,
            "one free phone and one bot with room"
        );
        // The control: with bot-b's call gone it has room too.
        assert_eq!(available(&bots), 3);
    }

    #[test]
    fn a_member_counts_as_available_only_while_logged_in_and_not_on_a_break() {
        let available = |directory: &StaticDirectory| {
            let readings = serde_json::to_value(read(&listed(), None, directory, &queues()));
            readings.expect("serialises")[3]["agents_available"].clone()
        };
        assert_eq!(available(&live()), 2);
        let logged_in = live().with_queue_login("sales", "203");
        assert_eq!(available(&logged_in), 3);
        // 203 and 202 take a break, one who logs in and one who does not.
        let on_a_break = logged_in
            .with_queue_pause("sales", "202")
            .with_queue_pause("sales", "203");
        assert_eq!(available(&on_a_break), 1);
    }

    #[test]
    fn an_extension_on_do_not_disturb_is_unavailable_to_the_bot_as_extension_ring_group_member_and_agent()
     {
        // The control: 202 free reads as available everywhere it appears.
        let free = read(&listed(), None, &live(), &queues());
        let on_do_not_disturb = read(
            &listed(),
            None,
            &live().with_do_not_disturb("202"),
            &queues(),
        );
        assert_eq!(
            serde_json::to_value(&free).expect("serialises")[1]["available"],
            2
        );
        assert_eq!(
            serde_json::to_value(&free).expect("serialises")[3]["agents_available"],
            2
        );
        let read_back = serde_json::to_value(&on_do_not_disturb).expect("serialises");
        assert_eq!(
            read_back[1]["available"], 1,
            "202 is left out of the ring group"
        );
        assert_eq!(
            read_back[3]["agents_available"], 1,
            "202 is left out of the queue"
        );
        let alone = read(
            &[destination(
                "free",
                TransferTarget::Extension(ExtensionId::from("202")),
            )],
            None,
            &live().with_do_not_disturb("202"),
            &BTreeMap::new(),
        );
        assert_eq!(
            alone[0].reading,
            Reading::Extension {
                state: ExtensionState::Unavailable
            }
        );
    }

    #[test]
    fn an_extension_bound_to_a_teams_user_reads_available_and_busy_on_a_call_and_an_unbound_one_does_not()
     {
        let read_one = |extension: &str, directory: &StaticDirectory| {
            read(
                &[destination(
                    "colleague",
                    TransferTarget::Extension(ExtensionId::from(extension)),
                )],
                None,
                directory,
                &BTreeMap::new(),
            )
            .remove(0)
            .reading
        };
        let state = |state| Reading::Extension { state };
        // 206 rings a Teams user and has no phone registered; 299 has neither a phone nor Teams.
        let teams = live().with_teams_line("206");
        assert_eq!(read_one("206", &teams), state(ExtensionState::Available));
        // The cluster has the Teams user on a call.
        let on_a_call = live()
            .with_teams_line("206")
            .with_extension_state("206", ExtensionState::Busy);
        assert_eq!(read_one("206", &on_a_call), state(ExtensionState::Busy));
        // The controls: the same number unbound is a phone that is not there, and 299 stays unavailable
        // beside a bound 206.
        assert_eq!(read_one("206", &live()), state(ExtensionState::Unavailable));
        assert_eq!(read_one("299", &teams), state(ExtensionState::Unavailable));
    }

    #[test]
    fn a_ring_group_counts_a_teams_bound_member_as_available_only_while_not_on_a_call() {
        let group = [destination(
            "team",
            TransferTarget::RingGroup(vec![
                ExtensionId::from("202"),
                ExtensionId::from("206"),
                ExtensionId::from("299"),
            ]),
        )];
        let available = |directory: &StaticDirectory| {
            serde_json::to_value(read(&group, None, directory, &BTreeMap::new()))
                .expect("serialises")[0]["available"]
                .clone()
        };
        // 202 is a free phone, 206 rings Teams, 299 is nothing.
        assert_eq!(available(&live()), 1, "the control: without Teams only 202");
        let teams = live().with_teams_line("206");
        assert_eq!(available(&teams), 2);
        assert_eq!(
            available(&teams.with_extension_state("206", ExtensionState::Busy)),
            1,
            "a Teams user on a call is not available"
        );
    }

    #[test]
    fn agents_present_counts_agents_on_a_call_but_not_those_away_or_logged_out() {
        let present = |directory: &StaticDirectory| {
            let readings = serde_json::to_value(read(&listed(), None, directory, &queues()));
            let queue = &readings.expect("serialises")[3];
            (
                queue["agents_available"].clone(),
                queue["agents_present"].clone(),
            )
        };
        // 201 is on a call, 202 and 204 are free, 203 has not logged in and 205 is not registered.
        assert_eq!(present(&live()), (json!(2), json!(3)));
        // 203 logging in makes one more present; the control that the logged-out one was left out.
        let logged_in = live().with_queue_login("sales", "203");
        assert_eq!(present(&logged_in), (json!(3), json!(4)));
        // A break takes 202 out of both; being on a call takes 201 out of available only.
        let on_a_break = logged_in.with_queue_pause("sales", "202");
        assert_eq!(present(&on_a_break), (json!(2), json!(3)));
        // Do-not-disturb is away too.
        assert_eq!(
            present(&live().with_do_not_disturb("204")),
            (json!(1), json!(2))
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
                 "agents_present": 3, "longest_wait_secs": 42, "expected_wait_secs": null}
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
