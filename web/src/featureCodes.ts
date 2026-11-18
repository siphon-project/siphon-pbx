// What the console says about a feature code.

import type { FeatureAction, FeatureCode, ForwardWhen, Toggle } from "./api/types";

/**
 * The characters a feature code may begin with, and what keeps it out of every number namespace.
 *
 * `feature_codes::RESERVED_PREFIXES` in the Rust core is the same list, and the server is the one that
 * decides: this copy exists so the form can grey its own button out instead of letting an operator press
 * it and read a toast. `a_feature_code_can_never_be_a_number` is what actually holds the namespaces
 * apart, and it is a Rust test, because the rule it holds this to is Rust's.
 */
export const RESERVED_PREFIXES = ["*", "#"];

/** The longest a code may be, the prefix included. Mirrors `feature_codes::CODE_LENGTH`'s end. */
export const LONGEST_CODE = 16;

/** Whether the text is shaped like a feature code: a reserved prefix, then only what a keypad sends. */
export function isFeatureCode(code: string): boolean {
  if (code.length < 2 || code.length > LONGEST_CODE) return false;
  if (!RESERVED_PREFIXES.includes(code.charAt(0))) return false;
  return [...code.slice(1)].every((character) => /[0-9]/.test(character) || RESERVED_PREFIXES.includes(character));
}

/**
 * What a code does, in a sentence fragment for the list.
 *
 * Names the override rather than its id, and says plainly when the override has gone: a code pointing at
 * nothing still dials, so an operator reading the list needs to see that rather than a bare uuid.
 */
export function describeFeatureCode(code: FeatureCode, toggles: Toggle[]): string {
  // Read once, so the narrowing below survives into the closure underneath it.
  const action = code.action;
  if (action.kind === "set_do_not_disturb") {
    if (action.state === "flip") return "flips do not disturb for the phone that dials it";
    return `sets do not disturb ${action.state} for the phone that dials it`;
  }
  if (action.kind === "forward") {
    // Both forms, as a pickup's sentence has both: bare, the code has nowhere to forward to.
    return `forwards ${FORWARD_WORDS[action.when]} of the phone that dials it to the number dialled after the code`;
  }
  if (action.kind === "cancel_forward") {
    if (action.when === "all") return "cancels every forward of the phone that dials it";
    return `cancels the forward of ${FORWARD_WORDS[action.when]} of the phone that dials it`;
  }
  if (action.kind === "pick_up") {
    // Both forms, because they are one code and an operator reading the list has to know that dialling
    // the code with an extension after it is a different call from dialling it bare.
    return "picks up a ringing call — dialled alone, whichever has rung longest; with an extension after it, that one's";
  }
  const toggle = toggles.find((candidate) => candidate.id === action.toggle);
  const name = toggle ? `“${toggle.name}”` : "an override that no longer exists";
  if (action.state === "flip") return `flips ${name}`;
  return `turns ${name} ${action.state}`;
}

/** What each forward covers, as the sentence above reads it. */
export const FORWARD_WORDS: Record<ForwardWhen, string> = {
  always: "every call",
  busy: "calls that find the phone busy",
  no_answer: "calls the phone does not answer",
};

/**
 * Whether a code of this kind may announce something once it did what it says.
 *
 * Every kind but a pickup: that one puts two people straight through to each other, so there is nothing to
 * play it to. `feature_codes::check_confirmation_suits` and a database constraint hold the same rule.
 */
export function canAnnounce(action: FeatureAction): boolean {
  return action.kind !== "pick_up";
}

/** A code the console offers to fill the form with. Nothing is claimed until the operator saves it. */
export interface SuggestedCode {
  code: string;
  name: string;
  action: FeatureAction;
}

/**
 * The conventional codes for a desk phone's own forwarding and do-not-disturb.
 *
 * Suggestions only: pressing one fills the form in and the operator still has to claim it, and one that
 * the organisation has already claimed is not offered again. `*72` has nowhere to forward to until a
 * number is dialled after it, which is why its name says so.
 */
export const SUGGESTED_CODES: SuggestedCode[] = [
  { code: "*72", name: "Forward all calls", action: { kind: "forward", when: "always" } },
  { code: "*73", name: "Cancel forward of all calls", action: { kind: "cancel_forward", when: "always" } },
  { code: "*90", name: "Forward when busy", action: { kind: "forward", when: "busy" } },
  { code: "*91", name: "Cancel forward when busy", action: { kind: "cancel_forward", when: "busy" } },
  { code: "*92", name: "Forward when unanswered", action: { kind: "forward", when: "no_answer" } },
  { code: "*93", name: "Cancel forward when unanswered", action: { kind: "cancel_forward", when: "no_answer" } },
  { code: "*78", name: "Do not disturb on", action: { kind: "set_do_not_disturb", state: "on" } },
  { code: "*79", name: "Do not disturb off", action: { kind: "set_do_not_disturb", state: "off" } },
];

/** The suggestions the organisation has not already claimed a code for. */
export function unclaimedSuggestions(claimed: FeatureCode[]): SuggestedCode[] {
  const taken = new Set(claimed.map((code) => code.code));
  return SUGGESTED_CODES.filter((suggestion) => !taken.has(suggestion.code));
}
