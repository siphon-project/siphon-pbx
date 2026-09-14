// What the UI starts with: the site siphon-pbx says this host is, and the link that was opened.

import type { Status } from "./api/types";

export type Start =
  /** A host siphon-pbx serves nothing at. */
  | { kind: "unknown-site" }
  /** The operator address before any operator exists: create the first, with the code from the log's link. */
  | { kind: "operator-setup"; code: string }
  /** The operator address: the operator's session decides between signing in and the console. */
  | { kind: "operator" }
  /** An organisation's hostname, opened from its invite link. */
  | { kind: "invite"; token: string }
  /** An organisation's hostname: the user's session decides between signing in and the app. */
  | { kind: "organisation" };

export function startFor(status: Status, location: URL): Start {
  switch (status.site) {
    case "unknown":
      return { kind: "unknown-site" };
    case "operator":
      return status.setup_required
        ? { kind: "operator-setup", code: (location.searchParams.get("code") ?? "").trim() }
        : { kind: "operator" };
    case "organisation": {
      const token = location.pathname === "/setup" ? (location.searchParams.get("invite") ?? "").trim() : "";
      return token ? { kind: "invite", token } : { kind: "organisation" };
    }
  }
}
