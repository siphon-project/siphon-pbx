// An organisation's own access rules, as the pages show them: which addresses may use its web interface, call
// it and register its phones.
//
// The server decides every request by these rules and refuses a change that would shut out the address making
// it, so nothing here is a gate. What this adds is that an administrator reads what a list means before saving
// it, above all that the first allow rule refuses every address the list does not name.

import { ApiError } from "./api/client";
import type { AccessRule, RuleAction } from "./api/types";

/** What the rules mean, in one sentence. */
export function describeRules(rules: AccessRule[]): string {
  const allows = rules.filter((rule) => rule.action === "allow").length;
  const denies = rules.length - allows;
  if (rules.length === 0) return "No rules: every address may use this organisation.";
  const allowed =
    allows === 0
      ? "Every address may use this organisation"
      : `Only the ${allows === 1 ? "network" : `${allows} networks`} allowed below may use this organisation`;
  return denies === 0
    ? `${allowed}.`
    : `${allowed}, except the ${denies === 1 ? "network" : `${denies} networks`} denied.`;
}

/** A warning about what adding a rule with `action` does that is easy to miss, or null when there is none. */
export function warningFor(rules: AccessRule[], action: RuleAction): string | null {
  if (action === "allow" && !rules.some((rule) => rule.action === "allow")) {
    return "The first allow rule makes this an allow list: every address it does not name is refused, including anyone working from somewhere else, your carrier's calls unless you allow its addresses too, and calls through Microsoft Teams or a mobile network, which arrive from their addresses rather than yours.";
  }
  return null;
}

/** What the rules do to calls and phones, which the card says whatever the rules are. */
export const CALLS_NOTICE =
  "These rules apply to calls and phone registrations too. A call from a refused address is answered 403 and a phone at one cannot register. Deny your carrier's address and your inbound calls stop; calls through Microsoft Teams come from Microsoft's addresses, and calls through a mobile network from that network's.";

/** Whether an error is the server refusing a change that would shut out the address making it. */
export function wouldRefuseYou(error: unknown): boolean {
  return error instanceof ApiError && error.code === "access_would_refuse_you";
}

/** Deny rules first, then allow rules, each by network: the order the server lists them in. */
export function ordered(rules: AccessRule[]): AccessRule[] {
  return [...rules].sort(
    (left, right) =>
      (left.action === right.action ? 0 : left.action === "deny" ? -1 : 1) ||
      left.network.localeCompare(right.network),
  );
}
