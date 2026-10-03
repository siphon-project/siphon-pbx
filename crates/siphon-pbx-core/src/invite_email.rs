//! Emailing an invite's one-time link to the address it was made for.
//!
//! **When.** At the moment the invite is issued, inside the request that issues it, and only then: the
//! link carries a token of which only a hash is stored, so once the request is over nothing on this
//! machine can write the link again. That is why there is no outbox here, unlike a voicemail's email
//! ([`crate::voicemail_email`]): a queued row would have to hold the token in clear, which is exactly what
//! storing only its hash is for. Nothing is retried; inviting the address again makes a new link, voids
//! the old one and sends the new one.
//!
//! **Through which server.** An invite to join an organisation leaves through that organisation's mail
//! server, or the instance default when it has none ([`mail::resolve`]). An invite an operator issues (an
//! organisation's first administrator, another operator) leaves through the instance default alone: it is
//! the operator's mail, and an organisation with no administrator yet has nobody who chose a server for it.
//!
//! **Never in the way.** The invite exists before any of this runs, and whoever issued it is shown the link
//! whatever happens here. So this answers with what happened ([`Emailed`]) and never with an error: no
//! server set up, a server that refuses, and a server that has stopped answering all leave a usable invite.
//! The send is bounded ([`SEND_DEADLINE`]) because somebody is waiting on the request.
//!
//! **Never in a log.** [`Invitation`] has no `Debug`, the message built from it is handed to the mail
//! server and to nothing else, and what is logged on a failure is which kind of invite, for which
//! organisation, and what the server said.

use std::time::Duration;

use serde::Serialize;

use crate::TenantId;
use crate::db::Database;
use crate::mail::{self, MailError, Message};
use crate::organisation;
use crate::seal::MasterKey;
use crate::users::Role;

/// How long emailing an invite may take as a whole. Shorter than any other send: an administrator is
/// looking at a button while it runs, and the link is on its way to them regardless.
pub const SEND_DEADLINE: Duration = Duration::from_secs(15);
/// The longest name put in a subject or a body, in characters: as long as a name here can be.
const MAX_NAME: usize = 80;

/// What somebody is invited to.
#[derive(Clone, Copy)]
pub enum Invited<'a> {
    /// To join an organisation, by one of its administrators.
    Join {
        organisation: &'a TenantId,
        role: Role,
    },
    /// To set an organisation up as its first administrator, by an operator.
    SetUp { organisation: &'a TenantId },
    /// To become an operator of this siphon-pbx, by an operator.
    Operate,
}

impl<'a> Invited<'a> {
    /// The organisation the invite is to, if it is to one.
    fn organisation(self) -> Option<&'a TenantId> {
        match self {
            Self::Join { organisation, .. } | Self::SetUp { organisation } => Some(organisation),
            Self::Operate => None,
        }
    }

    /// The organisation whose mail server the invite leaves through; none is the instance default.
    fn leaves_through(self) -> Option<&'a TenantId> {
        match self {
            Self::Join { organisation, .. } => Some(organisation),
            Self::SetUp { .. } | Self::Operate => None,
        }
    }

    /// The kind of invite, as a log line names it.
    fn kind(self) -> &'static str {
        match self {
            Self::Join { .. } => "join",
            Self::SetUp { .. } => "set_up",
            Self::Operate => "operate",
        }
    }
}

/// An invite just issued, as its email says it. No `Debug`: the link is a way in, and a value that can be
/// printed ends up in a log.
#[derive(Clone, Copy)]
pub struct Invitation<'a> {
    /// The address the invite was made for.
    pub to: &'a str,
    /// The name of whoever issued it.
    pub invited_by: &'a str,
    pub invited: Invited<'a>,
    /// The one-time link, exactly as whoever issued it is shown it.
    pub link: &'a str,
    pub expires_at: jiff::Timestamp,
}

/// What became of emailing an invite. The invite itself exists either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "emailed", content = "email_error", rename_all = "snake_case")]
pub enum Emailed {
    /// The mail server took it.
    Sent,
    /// No mail server is set up for it to leave through.
    NotConfigured,
    /// The mail server refused it, could not be reached, or did not answer in time. The text is what went
    /// wrong, the server's own reply included.
    Failed(String),
}

/// Email `invitation` to the address it was made for, taking at most `deadline` over the mail server
/// ([`SEND_DEADLINE`] in the server itself).
pub async fn send(
    database: &Database,
    key: Option<&MasterKey>,
    invitation: &Invitation<'_>,
    deadline: Duration,
) -> Emailed {
    let invited = invitation.invited;
    let organisation = invited.organisation().map(TenantId::as_str);
    match deliver(database, key, invitation, deadline).await {
        Ok(()) => {
            tracing::info!(kind = invited.kind(), organisation, "an invite was emailed");
            Emailed::Sent
        }
        Err(MailError::NotConfigured) => {
            tracing::info!(
                kind = invited.kind(),
                organisation,
                "an invite was not emailed: no mail server is set up for it to leave through. Its link was shown to whoever issued it"
            );
            Emailed::NotConfigured
        }
        Err(error) => {
            tracing::warn!(
                kind = invited.kind(),
                organisation,
                %error,
                "an invite could not be emailed; it was made all the same, and its link was shown to whoever issued it"
            );
            Emailed::Failed(match error {
                // What the database said is for the log above, not for a browser.
                MailError::Store(_) => "the mail settings could not be read".to_owned(),
                other => other.to_string(),
            })
        }
    }
}

/// Resolve the server, write the message and hand it over.
async fn deliver(
    database: &Database,
    key: Option<&MasterKey>,
    invitation: &Invitation<'_>,
    deadline: Duration,
) -> Result<(), MailError> {
    let invited = invitation.invited;
    let transport = mail::resolve(database, key, invited.leaves_through()).await?;
    let organisation = match invited.organisation() {
        Some(tenant) => Some(organisation::get(database, tenant).await?),
        None => None,
    };
    let message = compose(
        invitation,
        organisation
            .as_ref()
            .map(|organisation| (organisation.name.as_str(), organisation.time_zone.as_str())),
    );
    mail::send_within(&transport, &message, deadline).await
}

/// The email about an invite. `organisation` is the name and the time zone of the organisation it is to.
fn compose(invitation: &Invitation<'_>, organisation: Option<(&str, &str)>) -> Message {
    let by = match mail::one_line(invitation.invited_by, MAX_NAME) {
        name if name.is_empty() => "Somebody".to_owned(),
        name => name,
    };
    let (name, time_zone) = match organisation {
        Some((name, time_zone)) => (mail::one_line(name, MAX_NAME), time_zone),
        None => (String::new(), "UTC"),
    };
    let name = if name.is_empty() {
        "an organisation".to_owned()
    } else {
        name
    };
    let (subject, invited, opens) = match invitation.invited {
        Invited::Join {
            role: Role::Admin, ..
        } => (
            format!("{by} invited you to {name}"),
            format!(
                "{by} invited you to join {name} as an administrator: you set up its phones, numbers and call flows, and its people."
            ),
            "Open this link to choose your name and password:",
        ),
        Invited::Join {
            role: Role::Member, ..
        } => (
            format!("{by} invited you to {name}"),
            format!(
                "{by} invited you to join {name} as a member: you hear the voicemail of the extensions you are given and see your own calls."
            ),
            "Open this link to choose your name and password:",
        ),
        Invited::SetUp { .. } => (
            format!("{by} invited you to set up {name}"),
            format!(
                "{by} invited you to set up {name} as its first administrator: you name the organisation, choose its extensions, and run its phones, numbers and call flows from then on."
            ),
            "Open this link to set it up and choose your password:",
        ),
        Invited::Operate => (
            format!("{by} invited you to be an operator of this PBX"),
            format!(
                "{by} invited you to be an operator of this PBX: an operator runs it, creates its organisations, and can read every organisation's calls."
            ),
            "Open this link to choose your name and password:",
        ),
    };
    let text = format!(
        "{invited}\r\n\r\n{opens}\r\n\r\n{link}\r\n\r\nThe link works once, until {until}. You sign in with {to} afterwards.\r\nIf it has stopped working, ask {by} to invite you again.\r\n\r\nIf you did not expect this, ignore this message: nothing happens unless the link is opened.\r\n",
        link = invitation.link,
        until = mail::on_the_clock(invitation.expires_at, time_zone),
        to = mail::one_line(invitation.to, 254),
    );
    Message {
        to: invitation.to.to_owned(),
        subject,
        text,
        attachment: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://office.example.com/join?invite=0f3a9c";

    fn invitation<'a>(invited_by: &'a str, invited: Invited<'a>) -> Invitation<'a> {
        Invitation {
            to: "sam@example.com",
            invited_by,
            invited,
            link: LINK,
            expires_at: "2026-10-06T12:05:00Z".parse().expect("instant"),
        }
    }

    fn office() -> TenantId {
        TenantId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b")
    }

    #[test]
    fn each_kind_says_who_invited_to_what_as_what_until_when_and_that_the_link_works_once() {
        let office = office();
        let organisation = Some(("Example Office", "Europe/Amsterdam"));
        let member = compose(
            &invitation(
                "Alex Morgan",
                Invited::Join {
                    organisation: &office,
                    role: Role::Member,
                },
            ),
            organisation,
        );
        assert_eq!(member.to, "sam@example.com");
        assert_eq!(member.subject, "Alex Morgan invited you to Example Office");
        assert!(
            member
                .text
                .starts_with("Alex Morgan invited you to join Example Office as a member:"),
            "{}",
            member.text
        );
        assert!(
            member.text.contains(&format!("\r\n\r\n{LINK}\r\n\r\n")),
            "the link is a line of its own: {}",
            member.text
        );
        assert!(
            member
                .text
                .contains("The link works once, until 2026-10-06 14:05 (Europe/Amsterdam)."),
            "{}",
            member.text
        );
        assert_eq!(member.attachment, None);

        let administrator = compose(
            &invitation(
                "Alex Morgan",
                Invited::Join {
                    organisation: &office,
                    role: Role::Admin,
                },
            ),
            organisation,
        );
        assert!(
            administrator.text.contains("as an administrator:"),
            "{}",
            administrator.text
        );
        assert!(!administrator.text.contains("as a member"));

        let first = compose(
            &invitation(
                "Robin Hale",
                Invited::SetUp {
                    organisation: &office,
                },
            ),
            organisation,
        );
        assert_eq!(
            first.subject,
            "Robin Hale invited you to set up Example Office"
        );
        assert!(
            first.text.contains("as its first administrator:"),
            "{}",
            first.text
        );

        let operator = compose(&invitation("Robin Hale", Invited::Operate), None);
        assert_eq!(
            operator.subject,
            "Robin Hale invited you to be an operator of this PBX"
        );
        assert!(
            operator.text.contains("an operator of this PBX:"),
            "{}",
            operator.text
        );
        // An operator belongs to no organisation, so there is no clock of one to say the time on.
        assert!(
            operator.text.contains("until 2026-10-06 12:05 (UTC)."),
            "{}",
            operator.text
        );
        for message in [&member, &administrator, &first, &operator] {
            assert_eq!(message.text.matches(LINK).count(), 1, "{}", message.text);
            assert!(message.text.contains("works once"), "{}", message.text);
        }
    }

    #[test]
    fn a_name_cannot_break_out_of_the_subject_or_start_a_line_of_its_own() {
        let office = office();
        let message = compose(
            &invitation(
                "Alex\r\nBcc: someone@example.com",
                Invited::Join {
                    organisation: &office,
                    role: Role::Member,
                },
            ),
            Some(("Example\r\nOffice\u{0}", "Europe/Amsterdam")),
        );
        assert_eq!(
            message.subject,
            "Alex Bcc: someone@example.com invited you to Example Office"
        );
        assert!(!message.subject.chars().any(char::is_control));
        assert!(
            !message.text.contains("\r\nBcc:") && !message.text.contains('\u{0}'),
            "{}",
            message.text
        );
        // The same names without the breaks read the same way, so the cleaning is what removed them.
        let plain = compose(
            &invitation(
                "Alex Bcc: someone@example.com",
                Invited::Join {
                    organisation: &office,
                    role: Role::Member,
                },
            ),
            Some(("Example Office", "Europe/Amsterdam")),
        );
        assert_eq!(plain.subject, message.subject);
        assert_eq!(plain.text, message.text);
    }

    #[test]
    fn an_organisations_invite_leaves_through_its_own_server_and_an_operators_through_the_instance_default()
     {
        let office = office();
        assert_eq!(
            Invited::Join {
                organisation: &office,
                role: Role::Admin
            }
            .leaves_through(),
            Some(&office)
        );
        assert_eq!(
            Invited::SetUp {
                organisation: &office
            }
            .leaves_through(),
            None
        );
        assert_eq!(Invited::Operate.leaves_through(), None);
    }

    #[test]
    fn what_became_of_the_email_is_two_fields_beside_the_invite() {
        assert_eq!(
            serde_json::to_value(Emailed::Sent).expect("json"),
            serde_json::json!({ "emailed": "sent" })
        );
        assert_eq!(
            serde_json::to_value(Emailed::NotConfigured).expect("json"),
            serde_json::json!({ "emailed": "not_configured" })
        );
        assert_eq!(
            serde_json::to_value(Emailed::Failed("451 try again later".to_owned())).expect("json"),
            serde_json::json!({ "emailed": "failed", "email_error": "451 try again later" })
        );
    }
}
