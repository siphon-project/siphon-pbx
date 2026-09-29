//! Who may see what inside an organisation.
//!
//! An administrator sees everything of their organisation, and so does an operator acting as it. A member
//! sees only what is theirs: today, the mailboxes of the extensions they hold. The filter lives here and in
//! the SQL of the query it guards, never in the API or the page, so there is one answer to "whose is this"
//! and a route cannot forget to ask it.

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
/// A member sees the mailbox of an extension they hold and no other: a mailbox a team shares has no
/// extension, so it is an administrator's until members can be given it.
pub(crate) fn visible_mailbox(tenant: usize, member: usize) -> String {
    format!(
        "mailboxes.tenant_id = ${tenant}::text::uuid
         AND (${member}::text IS NULL OR EXISTS (
             SELECT 1 FROM extensions
             WHERE extensions.tenant_id = mailboxes.tenant_id
               AND extensions.number = mailboxes.extension_number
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
    fn the_mailbox_condition_binds_the_parameters_it_is_given() {
        let condition = visible_mailbox(3, 7);
        assert!(condition.contains("$3::text::uuid"));
        assert!(condition.contains("$7::text IS NULL"));
        assert!(condition.contains("extensions.user_id = $7::text::uuid"));
        assert!(!condition.contains("$1"));
    }
}
