// Operator tokens on their page: what each scope lets a program do, and whether a token still works.

import type { OperatorToken, OperatorTokenScope } from "./api/types";

/** The scopes an operator token can carry, in the order the page offers them, with what each opens. */
export const OPERATOR_SCOPES: { scope: OperatorTokenScope; label: string; opens: string }[] = [
  {
    scope: "organisations:read",
    label: "Read organisations",
    opens: "List the organisations and read one, with its hostnames, domains and IMS lines.",
  },
  {
    scope: "organisations:write",
    label: "Create and set up organisations",
    opens:
      "Create organisations and change how they are set up: name, time zone, hostnames, SIP domain, external reference, IMS settings, and the invite for the first administrator.",
  },
  {
    scope: "voice-bot:write",
    label: "Voice bot",
    opens: "Read, set and remove the voice bot this deployment provides for every organisation.",
  },
];

/** What no operator token can do, whatever its scopes: said on the page so nobody issues one hoping it might. */
export const NEVER_WITH_A_TOKEN =
  "No token can enter an organisation, read its calls, recordings, transcripts or voicemail, set its secrets, change the mail server, the brand or the operators, reach the System view or the captures, or issue another token.";

/** Whether a token still works at `now`, in milliseconds. A revoked or expired one stays listed. */
export function tokenState(
  token: Pick<OperatorToken, "expires_at" | "revoked_at">,
  now: number = Date.now(),
): "works" | "expired" | "revoked" {
  if (token.revoked_at !== null) return "revoked";
  return Date.parse(token.expires_at) <= now ? "expired" : "works";
}

/** The scopes a token carries, as the list shows them. */
export function scopeLabels(scopes: readonly OperatorTokenScope[]): string {
  return OPERATOR_SCOPES.filter((entry) => scopes.includes(entry.scope))
    .map((entry) => entry.label.toLowerCase())
    .join(", ");
}
