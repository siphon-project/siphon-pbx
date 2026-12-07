//! Which part of the console a handler belongs to, named at compile time.
//!
//! Every organisation extractor ([`crate::session::Acting`], `Destroying`, `HandlingASecret`,
//! `ReachingCallContent`) takes one of the markers below as its type parameter, so a handler cannot be
//! written without saying which section it is: there is no default. An administrator, or an operator
//! acting as the organisation, gets through whatever the marker says. A member gets through only when the
//! marker is a [`Section`] one **and** one of their permission groups grants it; [`AdminOnly`] is for what
//! can never be granted, because a grant over it would be a way to become an administrator.
//!
//! The mapping, by route (the sweep in `tests/api.rs` keeps its own copy of this table and checks it
//! against the router, so the two cannot drift apart silently):
//!
//! | marker           | routes |
//! |------------------|--------|
//! | [`Flows`]        | `/flows*`, `/flows/copilot`, `/flows/draft`, `/validate`, `/simulate`, `/directory` (the designer's read-only pickers) |
//! | [`Schedules`]    | `/schedules*`, `/toggles*` |
//! | [`Prompts`]      | `/prompts*` |
//! | [`Queues`]       | `/queues*` |
//! | [`Extensions`]   | `/extensions*` (incl. credential, holder, mailbox, registrations), `/credentials`, `/extensions/{number}/provisioning` |
//! | [`Mailboxes`]    | `/mailboxes*` (create, update, delete, members; reading and message handling are the member's own routes, widened to every mailbox) |
//! | [`Calls`]        | `/calls` (read), `/calls/live` and `/calls/live/{id}/hang-up`, `/calls/{id}/transcript` (members' own routes, widened to every call) |
//! | [`Recordings`]   | `/calls/{id}/recording*`, `/recordings*` (members' own routes, widened to every recording) |
//! | [`FeatureCodes`] | `/feature-codes*` |
//! | [`Trunks`]       | `/trunks*` |
//! | [`Settings`]     | `/organisation`, `/organisation/default-locale`, `/organisation/dialling-plan(s)`, `/organisation/outbound-flow`, `/organisation/websocket-origins`, `/system`, `/mail*` |
//! | [`Integrations`] | `/teams*`, `/whatsapp*`, `/arnacon*`, `/settings/transfer-destinations` |
//! | [`DataSharing`]  | `/ai/*`, `/voice-bots*`, `/voice-runtime`, `/provided-voice-bot`, `/provided-announcement-endpoint`, `/voice-bot-*`, `/announcement-endpoints*`, `/transcriber`, `/translator`, `/recording-delivery*`, `/recording-deliveries*`, `/cdr-delivery*`, `/cdr-deliveries*`, `/siprec` |
//! | [`AdminOnly`]    | `/users*`, `/tokens*`, `/settings/access*`, `/audit`, `/captures*`, `/identity-provider`, and the permission groups themselves |
//!
//! A mailbox's *own* message routes and a call's own routes stay open to every member through
//! `MembersToo`; the `Mailboxes` and `Calls` sections widen what those routes show from "mine" to
//! "everyone's" (see [`siphon_pbx_core::access::Viewer::for_user_in`]).

use siphon_pbx_core::permissions::Section;

/// What a handler asks of a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Nothing a member can be granted: an administrator only.
    Administrator,
    /// A permission group that grants this section.
    Section(Section),
}

/// A marker type naming a [`Need`].
pub trait Scope: Send + Sync + 'static {
    /// What a handler marked with this type asks of a member.
    const NEED: Need;
}

macro_rules! sections {
    ($($(#[$meta:meta])* $name:ident => $need:expr,)*) => {
        $(
            $(#[$meta])*
            pub struct $name;
            impl Scope for $name {
                const NEED: Need = $need;
            }
        )*
    };
}

sections! {
    /// Flows, the simulator and the copilot.
    Flows => Need::Section(Section::Flows),
    /// Schedules and toggles.
    Schedules => Need::Section(Section::Schedules),
    /// The prompt library.
    Prompts => Need::Section(Section::Prompts),
    /// Queues.
    Queues => Need::Section(Section::Queues),
    /// Extensions, credentials, provisioning and registrations.
    Extensions => Need::Section(Section::Extensions),
    /// Mailboxes.
    Mailboxes => Need::Section(Section::Mailboxes),
    /// The call log, path traces and transcripts.
    Calls => Need::Section(Section::Calls),
    /// Recordings: listing, playing, downloading and deleting them.
    Recordings => Need::Section(Section::Recordings),
    /// Feature codes.
    FeatureCodes => Need::Section(Section::FeatureCodes),
    /// Trunks.
    Trunks => Need::Section(Section::Trunks),
    /// Organisation settings.
    Settings => Need::Section(Section::Settings),
    /// Teams, Arnacon and transfer destinations.
    Integrations => Need::Section(Section::Integrations),
    /// Where caller data and audio can go: AI providers, voice bots, the transcriber, announcement
    /// endpoints, recording delivery.
    DataSharing => Need::Section(Section::DataSharing),
    /// Users, invitations, roles, permission groups, API tokens, access rules, the audit log and
    /// captures: never grantable.
    AdminOnly => Need::Administrator,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grantable_section_has_exactly_one_marker_and_admin_only_has_none() {
        let needs = [
            Flows::NEED,
            Schedules::NEED,
            Prompts::NEED,
            Queues::NEED,
            Extensions::NEED,
            Mailboxes::NEED,
            Calls::NEED,
            Recordings::NEED,
            FeatureCodes::NEED,
            Trunks::NEED,
            Settings::NEED,
            Integrations::NEED,
            DataSharing::NEED,
        ];
        let sections: Vec<Section> = needs
            .iter()
            .map(|need| match need {
                Need::Section(section) => *section,
                Need::Administrator => panic!("a grantable marker asks for an administrator"),
            })
            .collect();
        for section in Section::ALL {
            assert_eq!(
                sections.iter().filter(|held| **held == section).count(),
                1,
                "{section:?}"
            );
        }
        assert_eq!(AdminOnly::NEED, Need::Administrator);
    }
}
