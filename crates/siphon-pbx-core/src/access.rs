//! Who may see what inside an organisation.
//!
//! An administrator sees everything of their organisation, and so does an operator acting as it. A member
//! sees only what is theirs: the mailboxes of the extensions they hold and the shared mailboxes an
//! administrator gave them, and the calls their extensions placed or were rung by or that ended in one of
//! those mailboxes. The filter lives here and in
//! the SQL of the query it guards, never in the API or the page, so there is one answer to "whose is this"
//! and a route cannot forget to ask it.

use crate::permissions::{Section, Sections};
use crate::sessions::SessionUser;
use crate::users::Role;
use crate::{TenantId, UserId};

/// On whose behalf an organisation's records are read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Viewer {
    /// Everything of the organisation: an administrator, an operator acting as it, or the system itself.
    Everything(TenantId),
    /// Only what belongs to one member of the organisation.
    Own { tenant: TenantId, user: UserId },
}

impl Viewer {
    /// Who a signed-in user reads as: everything for an administrator, their own for a member.
    pub fn for_user(user: &SessionUser) -> Self {
        match user.role {
            Role::Admin => Self::Everything(user.tenant_id.clone()),
            Role::Member => Self::Own {
                tenant: user.tenant_id.clone(),
                user: user.user_id.clone(),
            },
        }
    }

    /// Who a signed-in user reads as when what is read belongs to `section`: everything for an
    /// administrator, and for a member everything too **if** one of their permission groups grants that
    /// section, otherwise only their own. `held` is the member's sections, read for this request.
    ///
    /// This is how a member in a group that grants `calls` or `mailboxes` sees every call or every
    /// mailbox rather than their own; the filter stays in the core query, which is only handed a wider
    /// viewer.
    pub fn for_user_in(user: &SessionUser, held: &Sections, section: Section) -> Self {
        match user.role {
            Role::Member if !held.contains(section) => Self::for_user(user),
            Role::Admin | Role::Member => Self::Everything(user.tenant_id.clone()),
        }
    }

    /// The organisation being read.
    pub fn tenant(&self) -> &TenantId {
        match self {
            Self::Everything(tenant) | Self::Own { tenant, .. } => tenant,
        }
    }

    /// The member whose own records are all that may be read, or `None` when everything may. This is the
    /// value bound to the member parameter of [`visible_mailbox`].
    pub(crate) fn member(&self) -> Option<&str> {
        match self {
            Self::Everything(_) => None,
            Self::Own { user, .. } => Some(user.as_str()),
        }
    }
}

/// A SQL condition on a row of `mailboxes` that holds when the viewer may see it, with the organisation
/// bound as parameter `$tenant` (text) and [`Viewer::member`] as parameter `$member` (text, null for
/// everything).
///
/// A member sees the mailbox of an extension they hold, and a mailbox a team shares that an administrator
/// has given them. A membership row on a personal mailbox grants nothing: that mailbox is its extension's
/// holder's, and there is one answer to whose it is.
pub(crate) fn visible_mailbox(tenant: usize, member: usize) -> String {
    format!(
        "mailboxes.tenant_id = ${tenant}::text::uuid
         AND (${member}::text IS NULL
              OR EXISTS (
                  SELECT 1 FROM extensions
                  WHERE extensions.tenant_id = mailboxes.tenant_id
                    AND extensions.number = mailboxes.extension_number
                    AND extensions.user_id = ${member}::text::uuid)
              OR (mailboxes.extension_number IS NULL AND EXISTS (
                  SELECT 1 FROM mailbox_members
                  WHERE mailbox_members.tenant_id = mailboxes.tenant_id
                    AND mailbox_members.mailbox_id = mailboxes.id
                    AND mailbox_members.user_id = ${member}::text::uuid)))"
    )
}

/// On a row of `calls`: one of the member's extensions placed it.
fn placed_by(member: usize) -> String {
    format!(
        "EXISTS (
             SELECT 1 FROM extensions
             WHERE extensions.tenant_id = calls.tenant_id
               AND extensions.number = calls.caller_extension
               AND extensions.user_id = ${member}::text::uuid)"
    )
}

/// On a row of `calls`: a leg of it rang one of the member's extensions, or with `answered` one that
/// answered.
///
/// Who answered is read from the legs and never from the call's outcome: a ring the control plane did not
/// name the winner of is recorded against the first extension it rang, which is a guess, and a guess must
/// not hand somebody else's conversation to the member it named.
fn rang(member: usize, answered: bool) -> String {
    let answered = if answered {
        "AND call_legs.outcome = 'answered'"
    } else {
        ""
    };
    format!(
        "EXISTS (
             SELECT 1 FROM call_legs
             JOIN extensions ON extensions.tenant_id = calls.tenant_id
                            AND extensions.number = call_legs.extension_number
             WHERE call_legs.call_id = calls.id
               AND extensions.user_id = ${member}::text::uuid
               {answered})"
    )
}

/// On a row of `calls`: it ended in a mailbox the member may see, with a message or without one.
fn reached_a_visible_mailbox(tenant: usize, member: usize) -> String {
    format!(
        "(calls.outcome->>'outcome' IN ('voicemail_left', 'no_message_left')
          AND EXISTS (
              SELECT 1 FROM mailboxes
              WHERE {} AND mailboxes.id::text = calls.outcome->>'mailbox'))",
        visible_mailbox(tenant, member)
    )
}

/// A SQL condition on a row of `calls` that holds when the viewer may see the call, bound as
/// [`visible_mailbox`] is.
///
/// A member sees a call one of their extensions placed, one that rang one of their extensions whoever took
/// it, and one that ended in a mailbox they may see. Whose an extension is, is who holds it now.
pub(crate) fn visible_call(tenant: usize, member: usize) -> String {
    format!(
        "calls.tenant_id = ${tenant}::text::uuid
         AND (${member}::text IS NULL OR {} OR {} OR {})",
        placed_by(member),
        rang(member, false),
        reached_a_visible_mailbox(tenant, member)
    )
}

/// A SQL condition on a row of `calls` that holds when the viewer may read what was said on it, its
/// transcript and its summary, bound as [`visible_mailbox`] is.
///
/// Narrower than [`visible_call`]: a member whose phone rang in a group and did not answer sees that the
/// call happened, not what was said to whoever did. What was said is theirs when they placed the call,
/// when their phone answered it, or when it ended in a mailbox they may see.
pub(crate) fn call_content_visible(tenant: usize, member: usize) -> String {
    format!(
        "calls.tenant_id = ${tenant}::text::uuid
         AND (${member}::text IS NULL OR {} OR {} OR {})",
        placed_by(member),
        rang(member, true),
        reached_a_visible_mailbox(tenant, member)
    )
}

/// A SQL expression on a row of `calls`: for a member, whether the call rang one of their extensions, none
/// of their phones answered it and they did not place it; null for a viewer who sees everything, for whom a
/// call is nobody's in particular to have missed.
pub(crate) fn missed_call(member: usize) -> String {
    format!(
        "CASE WHEN ${member}::text IS NULL THEN NULL
              ELSE {} AND NOT {} AND NOT {} END",
        rang(member, false),
        rang(member, true),
        placed_by(member)
    )
}

/// A SQL condition on a row of `call_legs` that holds when the viewer may see the leg: every leg for a
/// viewer who sees everything, only the legs that rang one of their own extensions for a member. A leg to
/// somebody else's phone names where that phone is.
pub(crate) fn visible_leg(member: usize) -> String {
    format!(
        "(${member}::text IS NULL OR EXISTS (
             SELECT 1 FROM calls
             JOIN extensions ON extensions.tenant_id = calls.tenant_id
                            AND extensions.number = call_legs.extension_number
             WHERE calls.id = call_legs.call_id
               AND extensions.user_id = ${member}::text::uuid))"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(role: Role) -> SessionUser {
        SessionUser {
            user_id: UserId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
            tenant_id: TenantId::new("1b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
            name: "Sam Carter".to_owned(),
            email: "sam@example.com".to_owned(),
            role,
        }
    }

    #[test]
    fn an_administrator_reads_everything_and_a_member_only_their_own() {
        let administrator = Viewer::for_user(&user(Role::Admin));
        assert_eq!(administrator.member(), None);
        assert_eq!(
            administrator.tenant().as_str(),
            "1b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"
        );
        let member = Viewer::for_user(&user(Role::Member));
        assert_eq!(
            member.member(),
            Some("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b")
        );
        assert_eq!(member.tenant(), administrator.tenant());
    }

    #[test]
    fn a_member_reads_everything_of_a_section_only_when_a_group_grants_that_section() {
        let sam = user(Role::Member);
        let held: Sections = [Section::Calls].into_iter().collect();
        // The positive control: the granted section widens the view.
        assert_eq!(
            Viewer::for_user_in(&sam, &held, Section::Calls),
            Viewer::Everything(sam.tenant_id.clone())
        );
        // Beside it, a section the groups do not grant, and no groups at all, stay their own.
        assert_eq!(
            Viewer::for_user_in(&sam, &held, Section::Mailboxes),
            Viewer::for_user(&sam)
        );
        assert_eq!(
            Viewer::for_user_in(&sam, &Sections::none(), Section::Calls),
            Viewer::for_user(&sam)
        );
        // An administrator reads everything whatever groups they are in.
        let alex = user(Role::Admin);
        assert_eq!(
            Viewer::for_user_in(&alex, &Sections::none(), Section::Calls),
            Viewer::Everything(alex.tenant_id.clone())
        );
    }

    #[test]
    fn the_mailbox_condition_binds_the_parameters_it_is_given() {
        let condition = visible_mailbox(3, 7);
        assert!(condition.contains("$3::text::uuid"));
        assert!(condition.contains("$7::text IS NULL"));
        assert!(condition.contains("extensions.user_id = $7::text::uuid"));
        assert!(!condition.contains("$1"));
    }
}
