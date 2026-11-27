// What the Translate step's form accepts, kept out of the component so it can be tested without a browser.
//
// The language is a BCP 47 tag, checked by the same function the spoken-language setting uses, so a tag
// the user's own setting accepts is one this step accepts. The difference is that it cannot be empty: a
// step with no language has nothing to translate, and the server refuses a document with a blank one.

import type { CalleeLanguage } from "../flow/model";
import { normaliseLanguageTag } from "../spokenLanguage";

/** Why `text` cannot be this step's language, or null. */
export function translateLanguageProblem(text: string): string | null {
  if (text.trim() === "") return "A language is needed: en, nl, zh-Hant, en-GB or es-419.";
  return normaliseLanguageTag(text) === null
    ? "Write a language, then optionally a script and a region: en, nl, zh-Hant, en-GB or es-419."
    : null;
}

/** The tag to store for `text`, or null while it is not one. A form keeps the previous value meanwhile. */
export function translateLanguageValue(text: string): string | null {
  return normaliseLanguageTag(text);
}

/** The callee's language moved to the other policy, carrying a language over so the field is not blank. */
export function calleeWithKind(callee: CalleeLanguage, kind: CalleeLanguage["kind"]): CalleeLanguage {
  if (callee.kind === kind) return callee;
  return callee.kind === "answering_user"
    ? { kind: "fixed", language: callee.fallback }
    : { kind: "answering_user", fallback: callee.language };
}

/** Why the callee's language leaves nothing to translate, or null. Mirrors the validator's refusal. */
export function sameLanguageProblem(caller: string, callee: CalleeLanguage): string | null {
  if (callee.kind !== "fixed") return null;
  const own = normaliseLanguageTag(caller);
  return own !== null && own === normaliseLanguageTag(callee.language)
    ? "The callee speaks the caller's own language, so there is nothing to translate."
    : null;
}
