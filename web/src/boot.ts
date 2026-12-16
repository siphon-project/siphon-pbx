// What the UI starts with: the site siphon-pbx says this host is, and the link that was opened.

import { ApiError } from "./api/client";
import type { Status } from "./api/types";

export type Start =
  /** A host siphon-pbx serves nothing at. */
  | { kind: "unknown-site" }
  /** The operator address before any operator exists: create the first, with the code from the log's link. */
  | { kind: "operator-setup"; code: string }
  /** The operator address: the operator's session decides between signing in and the console. */
  | { kind: "operator" }
  /** The operator address, opened from an invite to become an operator: creating that account. */
  | { kind: "operator-join"; token: string }
  /** An organisation's hostname, opened from its invite link. */
  | { kind: "invite"; token: string }
  /** An organisation's hostname, opened from an operator's one-time link: entering it to act as it. */
  | { kind: "view"; token: string }
  /** An organisation's hostname, opened from an invite to join it made by one of its administrators. */
  | { kind: "join"; token: string }
  /** An organisation's hostname: the user's session decides between signing in and the app. */
  | { kind: "organisation" }
  /** A disabled organisation's hostname, whatever the link: nothing here can be used, and the page says so. */
  | { kind: "organisation-disabled" }
  /** A site whose access rules refuse this address: nothing here answers it. `byDeployment` when it is the
   *  deployment's own country and network rules, which only the operator can change, rather than the
   *  organisation's. */
  | { kind: "access-refused"; byDeployment: boolean };

export function startFor(status: Status, location: URL): Start {
  switch (status.site) {
    case "unknown":
      return { kind: "unknown-site" };
    case "operator": {
      // Before anything else: nothing else at the console answers this address, setting up included.
      if (status.access_refused) return { kind: "access-refused", byDeployment: true };
      if (status.setup_required) return { kind: "operator-setup", code: (location.searchParams.get("code") ?? "").trim() };
      // /join?invite= brings in another operator. Only once one exists: before that nobody could have
      // issued it, and setup comes first.
      const token = location.pathname === "/join" ? (location.searchParams.get("invite") ?? "").trim() : "";
      return token ? { kind: "operator-join", token } : { kind: "operator" };
    }
    case "organisation": {
      // Before any link is read: an invite, a join or an operator's way in would all be refused.
      if (status.disabled) return { kind: "organisation-disabled" };
      if (status.access_refused) return { kind: "access-refused", byDeployment: status.refused_by_deployment };
      // Three links land on an organisation's hostname with a token in the query. They are told apart by
      // the path, so none can be mistaken for another: /setup?invite= onboards its first administrator,
      // /join?invite= adds somebody an administrator invited, and /view?token= lets an operator in to act as
      // the organisation.
      if (location.pathname === "/view") {
        const token = (location.searchParams.get("token") ?? "").trim();
        if (token) return { kind: "view", token };
      }
      if (location.pathname === "/join") {
        const token = (location.searchParams.get("invite") ?? "").trim();
        if (token) return { kind: "join", token };
      }
      const token = location.pathname === "/setup" ? (location.searchParams.get("invite") ?? "").trim() : "";
      return token ? { kind: "invite", token } : { kind: "organisation" };
    }
  }
}

/** What the app says when it could not start: that the PBX cannot be reached only when the request never got an
 *  answer, since anything else (a fault in the app itself, an answer it could not read) is not the server being
 *  down, and saying so sends whoever reads it to look in the wrong place. */
export function startFailure(error: unknown): { title: string; message: string } {
  const message = error instanceof Error ? error.message : String(error);
  if (error instanceof ApiError && error.code === "network") return { title: "The PBX cannot be reached", message };
  return { title: "The console could not start", message };
}
