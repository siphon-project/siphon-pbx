//! What a flow can look up about the PBX around it.
//!
//! The validator asks whether a flow's references exist; the executor asks for schedules, toggle
//! states and extension availability while a call runs. In production the core crate answers from
//! Postgres and Redis; the simulator and the tests use [`StaticDirectory`].

use std::collections::BTreeMap;

use crate::ids::{ExtensionId, MailboxId, PromptId, ScheduleId, ToggleId};
use crate::schedule::{Schedule, ScheduleOverride};

/// The default longest voicemail message, in seconds, when a mailbox does not set its own.
pub const DEFAULT_VOICEMAIL_MAX_SECS: u32 = 180;

/// Read-only access to the configuration and live state a flow depends on.
pub trait Directory {
    /// Whether the extension exists.
    fn has_extension(&self, extension: &ExtensionId) -> bool;
    /// Whether the extension can take a call right now (registered, not on do-not-disturb).
    fn extension_available(&self, extension: &ExtensionId) -> bool;
    /// The prompt's playing time in milliseconds, or `None` if it is not in the announcement
    /// library.
    fn prompt_duration_ms(&self, prompt: &PromptId) -> Option<u64>;
    /// Whether the prompt exists in the announcement library.
    fn has_prompt(&self, prompt: &PromptId) -> bool {
        self.prompt_duration_ms(prompt).is_some()
    }
    /// Whether the mailbox exists.
    fn has_mailbox(&self, mailbox: &MailboxId) -> bool;
    /// The mailbox's own greeting, if it has one.
    fn mailbox_greeting(&self, mailbox: &MailboxId) -> Option<PromptId>;
    /// The longest message the mailbox accepts, in seconds.
    fn mailbox_max_secs(&self, mailbox: &MailboxId) -> u32;
    /// The schedule, if it exists.
    fn schedule(&self, schedule: &ScheduleId) -> Option<&Schedule>;
    /// The schedule's manual override, if one is set.
    fn schedule_override(&self, schedule: &ScheduleId) -> Option<ScheduleOverride>;
    /// Whether the toggle exists.
    fn has_toggle(&self, toggle: &ToggleId) -> bool;
    /// Whether the toggle is switched on.
    fn toggle_on(&self, toggle: &ToggleId) -> bool;
}

/// A mailbox as the flow sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailboxSettings {
    pub greeting: Option<PromptId>,
    pub max_secs: Option<u32>,
}

/// An in-memory [`Directory`], built up with its `with_*` methods.
#[derive(Debug, Clone, Default)]
pub struct StaticDirectory {
    extensions: BTreeMap<ExtensionId, bool>,
    prompts: BTreeMap<PromptId, u64>,
    mailboxes: BTreeMap<MailboxId, MailboxSettings>,
    schedules: BTreeMap<ScheduleId, Schedule>,
    schedule_overrides: BTreeMap<ScheduleId, ScheduleOverride>,
    toggles: BTreeMap<ToggleId, bool>,
}

impl StaticDirectory {
    /// An empty directory.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an extension, available unless marked otherwise.
    pub fn with_extension(mut self, extension: impl Into<ExtensionId>, available: bool) -> Self {
        self.extensions.insert(extension.into(), available);
        self
    }

    /// Add a prompt with its playing time in milliseconds (the simulator uses it for timing).
    pub fn with_prompt(mut self, prompt: impl Into<PromptId>, duration_ms: u64) -> Self {
        self.prompts.insert(prompt.into(), duration_ms);
        self
    }

    /// Add a mailbox.
    pub fn with_mailbox(
        mut self,
        mailbox: impl Into<MailboxId>,
        settings: MailboxSettings,
    ) -> Self {
        self.mailboxes.insert(mailbox.into(), settings);
        self
    }

    /// Add a schedule.
    pub fn with_schedule(mut self, id: impl Into<ScheduleId>, schedule: Schedule) -> Self {
        self.schedules.insert(id.into(), schedule);
        self
    }

    /// Set a manual override on a schedule.
    pub fn with_schedule_override(
        mut self,
        id: impl Into<ScheduleId>,
        override_state: ScheduleOverride,
    ) -> Self {
        self.schedule_overrides.insert(id.into(), override_state);
        self
    }

    /// Add a toggle in the given position.
    pub fn with_toggle(mut self, toggle: impl Into<ToggleId>, on: bool) -> Self {
        self.toggles.insert(toggle.into(), on);
        self
    }
}

impl Directory for StaticDirectory {
    fn has_extension(&self, extension: &ExtensionId) -> bool {
        self.extensions.contains_key(extension)
    }

    fn extension_available(&self, extension: &ExtensionId) -> bool {
        self.extensions.get(extension).copied().unwrap_or(false)
    }

    fn prompt_duration_ms(&self, prompt: &PromptId) -> Option<u64> {
        self.prompts.get(prompt).copied()
    }

    fn has_mailbox(&self, mailbox: &MailboxId) -> bool {
        self.mailboxes.contains_key(mailbox)
    }

    fn mailbox_greeting(&self, mailbox: &MailboxId) -> Option<PromptId> {
        self.mailboxes
            .get(mailbox)
            .and_then(|settings| settings.greeting.clone())
    }

    fn mailbox_max_secs(&self, mailbox: &MailboxId) -> u32 {
        self.mailboxes
            .get(mailbox)
            .and_then(|settings| settings.max_secs)
            .unwrap_or(DEFAULT_VOICEMAIL_MAX_SECS)
    }

    fn schedule(&self, schedule: &ScheduleId) -> Option<&Schedule> {
        self.schedules.get(schedule)
    }

    fn schedule_override(&self, schedule: &ScheduleId) -> Option<ScheduleOverride> {
        self.schedule_overrides.get(schedule).cloned()
    }

    fn has_toggle(&self, toggle: &ToggleId) -> bool {
        self.toggles.contains_key(toggle)
    }

    fn toggle_on(&self, toggle: &ToggleId) -> bool {
        self.toggles.get(toggle).copied().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_things_are_absent_and_off() {
        let directory = StaticDirectory::new();
        assert!(!directory.has_extension(&ExtensionId::from("201")));
        assert!(!directory.extension_available(&ExtensionId::from("201")));
        assert!(!directory.toggle_on(&ToggleId::from("night")));
        assert!(directory.schedule(&ScheduleId::from("office")).is_none());
    }

    #[test]
    fn extensions_carry_their_availability() {
        let directory = StaticDirectory::new()
            .with_extension("201", true)
            .with_extension("202", false);
        assert!(directory.extension_available(&ExtensionId::from("201")));
        assert!(directory.has_extension(&ExtensionId::from("202")));
        assert!(!directory.extension_available(&ExtensionId::from("202")));
    }

    #[test]
    fn mailboxes_fall_back_to_the_default_message_length() {
        let directory = StaticDirectory::new()
            .with_mailbox("general", MailboxSettings::default())
            .with_mailbox(
                "sales",
                MailboxSettings {
                    greeting: Some(PromptId::from("sales-greeting")),
                    max_secs: Some(60),
                },
            );
        assert_eq!(
            directory.mailbox_max_secs(&MailboxId::from("general")),
            DEFAULT_VOICEMAIL_MAX_SECS
        );
        assert_eq!(directory.mailbox_max_secs(&MailboxId::from("sales")), 60);
        assert_eq!(
            directory.mailbox_greeting(&MailboxId::from("sales")),
            Some(PromptId::from("sales-greeting"))
        );
        assert_eq!(
            directory.mailbox_greeting(&MailboxId::from("general")),
            None
        );
    }

    #[test]
    fn prompts_know_their_duration() {
        let directory = StaticDirectory::new().with_prompt("menu", 6400);
        assert!(directory.has_prompt(&PromptId::from("menu")));
        assert_eq!(
            directory.prompt_duration_ms(&PromptId::from("menu")),
            Some(6400)
        );
        assert_eq!(directory.prompt_duration_ms(&PromptId::from("other")), None);
    }

    #[test]
    fn toggles_report_their_position() {
        let directory = StaticDirectory::new()
            .with_toggle("night", true)
            .with_toggle("lunch", false);
        assert!(directory.toggle_on(&ToggleId::from("night")));
        assert!(directory.has_toggle(&ToggleId::from("lunch")));
        assert!(!directory.toggle_on(&ToggleId::from("lunch")));
    }
}
