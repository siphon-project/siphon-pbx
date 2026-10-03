// What a page says after an invite is made: whether its link also went out by email, and what to do with
// the link shown beside it. One wording for the three places an invite is made (an organisation's users,
// the operators, an organisation's first administrator).

import type { Emailed } from "./api/types";

/** The notice above an invite's link. */
export interface InviteNotice {
  /** The notice's colour: done, something to do, something went wrong. */
  tone: "ok" | "info" | "warn";
  icon: "check" | "mail" | "warning";
  text: string;
}

/** What an invite just made says about its email. */
export interface MadeInvite {
  email: string;
  emailed: Emailed;
  email_error?: string;
}

/**
 * The notice for an invite just made. `until` is the day its link stops working, as the page writes
 * days. The link is shown under every one of these, so each says what it is still for.
 */
export function inviteNotice(invite: MadeInvite, until: string): InviteNotice {
  const once = `It works once, until ${until}, and is not shown again.`;
  switch (invite.emailed) {
    case "sent":
      return {
        tone: "ok",
        icon: "check",
        text: `Emailed to ${invite.email}. The link is here too, in case the mail does not arrive. ${once}`,
      };
    case "not_configured":
      return {
        tone: "info",
        icon: "mail",
        text: `No mail server is set up, so copy the link and send it to ${invite.email} yourself. ${once}`,
      };
    case "failed": {
      const why = (invite.email_error ?? "").trim().replace(/[.\s]+$/, "");
      return {
        tone: "warn",
        icon: "warning",
        text: `It could not be emailed${why ? `: ${why}` : ""}. Copy the link and send it to ${invite.email} yourself. ${once}`,
      };
    }
  }
}
