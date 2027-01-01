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
    opens: "Read, set and remove the voice bot and the translator this deployment provides for every organisation.",
  },
  {
    scope: "organisations:bots",
    label: "Organisations' own voice bots",
    opens:
      "List, set and delete an organisation's own voice bots by name, including the address its calls' audio is sent to, the bot's secret (write-only) and what the bot is told about each call. A token that holds it can point any organisation's calls at a bot of its choosing, so issue it only to a system you trust with that. It does not reach the bot this deployment provides, and no flow.",
  },
  {
    scope: "trunks:read",
    label: "Read trunks",
    opens: "List an organisation's trunks and read one: its host, transport and settings, never a password.",
  },
  {
    scope: "trunks:write",
    label: "Create and change trunks",
    opens:
      "Create, change and delete an organisation's trunks by name. Without the secrets scope it cannot set a password, clear one, or move a trunk that holds one to another host, port or transport.",
  },
  {
    scope: "trunks:secrets",
    label: "Trunk passwords",
    opens:
      "Set, replace or clear a trunk's password, and move a trunk that holds one. A token that holds it can send an organisation's trunk password to a host of its choosing, so issue it only to a system you trust with that. Used together with the create and change scope.",
  },
  {
    scope: "extensions:read",
    label: "Read extensions",
    opens: "List an organisation's extensions and read one: its name, mailbox and settings, never a credential.",
  },
  {
    scope: "extensions:write",
    label: "Create and change extensions",
    opens:
      "Create, rename and delete an organisation's extensions by number, give one its mailbox, and set its outbound caller id, outbound flow and whether its phone may register. It cannot issue, rotate, revoke or read a credential.",
  },
  {
    scope: "extensions:credentials",
    label: "Extension credentials",
    opens:
      "Issue, rotate and revoke the SIP credential an extension's phone registers with. The password is in the answer to the issue and nowhere else, and a token that holds this scope can register a phone of its own as any extension of the organisation, so issue it only to a system you trust with that.",
  },
  {
    scope: "numbers:read",
    label: "Read numbers",
    opens: "List every number, block of numbers and catch-all an organisation's flows claim, and the flow each leads to.",
  },
  {
    scope: "numbers:write",
    label: "Attach and detach numbers",
    opens:
      "Lead a number or a block of numbers to one of an organisation's flows, and take it away again. Each change is a new published version of that flow, made from its live version; a flow with unpublished changes is left alone and the request is refused. It cannot read or edit anything else of a flow.",
  },
  {
    scope: "flows:write",
    label: "Apply the default flow",
    opens:
      "Give an organisation the flow that hands every call to the voice bot you provide. It writes no other flow.",
  },
  {
    scope: "calls:web",
    label: "Web calls",
    opens:
      "Ask for single-use tokens that let a browser call into one of an organisation's flows or numbers without registering, and read back what became of one. Each call costs the organisation, so no other scope implies it. The organisation's limits are set with the organisations scopes.",
  },
  {
    scope: "calls:originate",
    label: "Place calls",
    opens:
      "Place a call for an organisation, to a number and a voice bot or an extension of that organisation, and read back what became of it. Each call costs the organisation, within its limits on calls placed through the API, so no other scope implies it.",
  },
  {
    scope: "cdrs:read",
    label: "Call detail records",
    opens:
      "Pull every organisation's call detail records by cursor, or one organisation's: who called whom, when, for how long and how it ended. They are billing data of every organisation at once, so no other scope implies it. It cannot change where records are delivered.",
  },
  {
    scope: "prompts:read",
    label: "Read prompts",
    opens:
      "List an organisation's prompts and download their audio. What a prompt holds is what callers are played, so no other scope implies it.",
  },
  {
    scope: "prompts:write",
    label: "Write prompts",
    opens:
      "Upload, replace and delete an organisation's prompts, so a hold prompt or a flow has audio to point at. A prompt that is still used cannot be deleted. No other scope implies it.",
  },
  {
    scope: "queues:read",
    label: "Queue status",
    opens:
      "Read how an organisation's queues are doing right now: callers waiting, the longest wait and how many agents are free. Counts only, never who is calling or who answers. No other scope implies it.",
  },
  {
    scope: "queues:agents",
    label: "Queue agents",
    opens:
      "Read which agents are logged in to an organisation's queues, and log them in and out. It decides who is offered callers and changes nothing else of a queue. No other scope implies it.",
  },
  {
    scope: "calls:history",
    label: "Call history",
    opens:
      "Read what happened to one call of an organisation, while it is up and after it: who was rung, which queue held the caller, which bot took them, and how each ended. It names callers and colleagues, so no other scope implies it.",
  },
];

/** What no operator token can do, whatever its scopes: said on the page so nobody issues one hoping it might. */
export const NEVER_WITH_A_TOKEN =
  "No token can enter an organisation, read its calls (its call detail records and the history of one call, which hold no audio or words, are the only things with a scope), recordings, transcripts or voicemail, change the mail server, the brand or the operators, reach the System view or the captures, or issue another token. A token reaches an organisation's secrets only through a secret scope, and only the ones listed above (trunk passwords, extension credentials); every other secret stays out of reach.";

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
