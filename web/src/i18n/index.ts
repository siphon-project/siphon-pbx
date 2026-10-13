// The language the app speaks, and `t()`, which every piece of text goes through.
//
// The active language is module state, not React state, so `t()` works anywhere: in a component, and in a
// plain helper such as `format.ts`, `flow/catalogue.ts` or `callLog.ts` that builds text with no React in
// sight. `useLocale()` is the one thing React needs: a component that calls it renders again when the
// language changes. The app's root calls it, so everything it renders follows; a component React would
// otherwise skip (one wrapped in `memo`, or a node the flow canvas renders itself) calls it too.

import { useSyncExternalStore } from "react";
import { type MessageArguments, type MessageKey, type Messages, type Plural, en } from "./en";
import { nl } from "./nl";

export type { MessageKey, Messages, Plural } from "./en";

/** A language the app has its text in. The server stores the same codes. */
export type Locale = "en" | "nl";

/** Every language, in the order a picker lists them. */
export const LOCALES: readonly Locale[] = ["en", "nl"];

/** Every language's text, by language. */
export const CATALOGUES: Readonly<Record<Locale, Messages>> = { en, nl };

/** The tag `Intl` formats a language's dates and numbers with. English is British English: day before
 *  month and a 24-hour clock, as the app has always shown them. */
const INTL_TAGS: Record<Locale, string> = { en: "en-GB", nl: "nl-NL" };

let active: Locale = "en";
const listeners = new Set<() => void>();

/** The language the app is speaking. */
export function locale(): Locale {
  return active;
}

/** The tag to hand `Intl.DateTimeFormat`, `Intl.NumberFormat` and `toLocaleString` for the active language. */
export function intlTag(of: Locale = active): string {
  return INTL_TAGS[of];
}

/** Speak `next`: every `t()` from now on answers in it, the page's `lang` says so, and every component that
 *  called `useLocale()` renders again. */
export function setLocale(next: Locale): void {
  if (typeof document !== "undefined") document.documentElement.lang = next;
  if (next === active) return;
  active = next;
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The active language, for a component that must render again when it changes. */
export function useLocale(): Locale {
  return useSyncExternalStore(subscribe, locale, locale);
}

/** Whether a stored or sent value names a language the app has. */
export function isLocale(value: unknown): value is Locale {
  return typeof value === "string" && (LOCALES as readonly string[]).includes(value);
}

/** The language a browser's preference list asks for: the first entry whose language the app has, so
 *  `nl-BE` is Dutch and `de, nl` is Dutch too. Null when it asks for none of them. */
export function browserLocale(languages: readonly string[]): Locale | null {
  for (const tag of languages) {
    const language = tag.trim().toLowerCase().split(/[-_]/)[0];
    if (isLocale(language)) return language;
  }
  return null;
}

/** Which language to speak, from the most specific say to the least: the person's own choice, then their
 *  organisation's default (a user's only), then their browser, then English. */
export function resolveLocale(sources: {
  choice?: Locale | null;
  organisationDefault?: Locale | null;
  browser?: readonly string[];
}): Locale {
  return sources.choice ?? sources.organisationDefault ?? browserLocale(sources.browser ?? []) ?? "en";
}

/** The languages this browser asks for, most wanted first. */
export function browserLanguages(): readonly string[] {
  if (typeof navigator === "undefined") return [];
  return navigator.languages?.length ? navigator.languages : navigator.language ? [navigator.language] : [];
}

type Params = Readonly<Record<string, string | number>>;

/**
 * The text `key` names in `messages`, with its placeholders filled in. A plural takes the form
 * `Intl.PluralRules` chooses for `count` in `of`; a number is written the way `of` writes a quantity, with
 * its grouping and decimal separator and at most one decimal. So pass an identifier (an extension, a phone
 * number, a year) as a string, or `2026` comes out as `2,026`, and round anything that needs more. A
 * placeholder with no value is left as it is, `{name}`, so a mistake shows on the page rather than as
 * "undefined"; the types make that a compile error for any caller of `t()`.
 *
 * Exported for the tests, which check it against messages of their own; the app calls `t()`.
 */
export function translate(messages: Readonly<Record<string, string | Plural>>, of: Locale, key: string, params: Params = {}): string {
  const message = messages[key];
  if (message === undefined) return key;
  const tag = intlTag(of);
  let text: string;
  if (typeof message === "string") text = message;
  else {
    const count = Number(params.count);
    text = new Intl.PluralRules(tag).select(count) === "one" ? message.one : message.other;
  }
  return text.replace(/\{(\w+)\}/g, (placeholder, name: string) => {
    const value = params[name];
    if (value === undefined) return placeholder;
    return typeof value === "number" ? new Intl.NumberFormat(tag, { maximumFractionDigits: 1 }).format(value) : value;
  });
}

/** The text `key` names in the active language: `t("account.language")`, `t("format.ago.minutes", { count: 4 })`. */
export function t<K extends MessageKey>(key: K, ...params: MessageArguments<K>): string {
  return translate(CATALOGUES[active], active, key, params[0] as Params | undefined);
}
