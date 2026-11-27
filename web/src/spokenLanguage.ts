// The language a person speaks on a call: a BCP 47 tag, as the form checks it.
//
// Not the language the console speaks to them (`locale`, which is one of the two the release has text for):
// this is what a call between them and somebody who speaks another language is translated from and into.
//
// The same subset the server accepts and the database checks (`siphon_pbx_flow::ids::LanguageTag`): a
// language of two or three letters, then optionally a script of four letters, then optionally a region of
// two letters or three digits. Variants, extensions and private use are refused, because nothing that
// consumes a spoken language can use them. The case is normalised on the way in (en, zh-Hant, en-GB,
// es-419), so `EN-gb` and `en-GB` are one tag. Only the shape is checked, not a registry: a well-formed tag
// for a language nobody speaks is accepted.

const SHAPE = /^([A-Za-z]{2,3})(?:-([A-Za-z]{4}))?(?:-([A-Za-z]{2}|[0-9]{3}))?$/;

/** The tag in its normal case, or null when it is outside the accepted subset. */
export function normaliseLanguageTag(text: string): string | null {
  const match = SHAPE.exec(text.trim());
  if (!match) return null;
  const language = (match[1] ?? "").toLowerCase();
  const script = match[2] ? match[2].charAt(0).toUpperCase() + match[2].slice(1).toLowerCase() : null;
  const region = match[3] ? match[3].toUpperCase() : null;
  return [language, script, region].filter((part): part is string => part !== null).join("-");
}

/** Why `text` cannot be saved as a spoken language, or null. Empty is fine: it clears the choice. */
export function spokenLanguageProblem(text: string): string | null {
  if (text.trim() === "") return null;
  return normaliseLanguageTag(text) === null
    ? "Write a language, then optionally a script and a region: en, nl, zh-Hant, en-GB or es-419."
    : null;
}

/** What to send for the field: the normalised tag, or null to clear the choice. */
export function spokenLanguageChoice(text: string): string | null {
  return text.trim() === "" ? null : normaliseLanguageTag(text);
}
