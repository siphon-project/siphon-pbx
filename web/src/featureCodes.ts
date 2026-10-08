// What the console says about a feature code.

import type { FeatureCode, Toggle } from "./api/types";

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
