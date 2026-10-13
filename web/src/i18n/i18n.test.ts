import { afterEach, describe, expect, it } from "vitest";
import { CATALOGUES, LOCALES, type Plural, browserLocale, intlTag, isLocale, locale, resolveLocale, setLocale, t, translate } from ".";

afterEach(() => setLocale("en"));

/** The placeholders a message names, whichever form of it: a plural's two forms together. */
function placeholders(message: string | Plural): string[] {
  const text = typeof message === "string" ? message : `${message.one} ${message.other}`;
  return [...new Set([...text.matchAll(/\{(\w+)\}/g)].map((found) => found[1] ?? ""))].sort();
}

/** What does not match between the source language and `other`, one line per problem. */
function parityProblems(source: Readonly<Record<string, string | Plural>>, other: Readonly<Record<string, string | Plural>>): string[] {
  const problems: string[] = [];
  for (const key of Object.keys(source)) {
    if (!(key in other)) problems.push(`${key}: missing`);
  }
  for (const [key, message] of Object.entries(other)) {
    const original = source[key];
    if (original === undefined) {
      problems.push(`${key}: not in the source language`);
      continue;
    }
    if (typeof original !== typeof message) problems.push(`${key}: a plural in one language and not the other`);
    if (typeof message !== "string" && (typeof message.one !== "string" || typeof message.other !== "string")) {
      problems.push(`${key}: a plural without both forms`);
    }
    const expected = placeholders(original).join(",");
    const found = placeholders(message).join(",");
    if (expected !== found) problems.push(`${key}: placeholders {${found}} where the source has {${expected}}`);
  }
  return problems;
}

describe("every language has the same text to say", () => {
  it("has every key, the same placeholders and the same plural shape in every language", () => {
    for (const language of LOCALES) {
      expect(parityProblems(CATALOGUES.en, CATALOGUES[language]), language).toEqual([]);
    }
  });

  // The check above is only worth something if it fails, so it is shown failing on each kind of drift.
  it("catches a missing key, an extra one, a renamed placeholder and a plural made plain", () => {
    const source = { "a.plain": "Hello {name}", "a.plural": { one: "{count} call", other: "{count} calls" } };
    expect(parityProblems(source, source)).toEqual([]);
    expect(parityProblems(source, { "a.plain": "Hallo {name}" })).toEqual(["a.plural: missing"]);
    expect(parityProblems(source, { ...source, "a.extra": "Extra" })).toEqual(["a.extra: not in the source language"]);
    expect(parityProblems(source, { ...source, "a.plain": "Hallo {naam}" })).toEqual([
      "a.plain: placeholders {naam} where the source has {name}",
    ]);
    expect(parityProblems(source, { ...source, "a.plural": "{count} gesprekken" })).toEqual([
      "a.plural: a plural in one language and not the other",
    ]);
  });
});

describe("t", () => {
  const messages = {
    greeting: "Hello {name}",
    calls: { one: "{count} call from {who}", other: "{count} calls from {who}" },
    plain: "Language",
  };

  it("fills in placeholders and chooses a plural's form by count, in English", () => {
    expect(translate(messages, "en", "plain")).toBe("Language");
    expect(translate(messages, "en", "greeting", { name: "Alex" })).toBe("Hello Alex");
    expect(translate(messages, "en", "calls", { count: 1, who: "201" })).toBe("1 call from 201");
    expect(translate(messages, "en", "calls", { count: 0, who: "201" })).toBe("0 calls from 201");
    expect(translate(messages, "en", "calls", { count: 3, who: "201" })).toBe("3 calls from 201");
    // A count is written as a quantity in the language: grouped, and with its decimal point.
    expect(translate(messages, "en", "calls", { count: 1500, who: "201" })).toBe("1,500 calls from 201");
  });

  it("chooses Dutch plural forms by Dutch rules and writes Dutch numbers", () => {
    const dutch = { calls: { one: "{count} gesprek", other: "{count} gesprekken" } };
    expect(translate(dutch, "nl", "calls", { count: 1 })).toBe("1 gesprek");
    expect(translate(dutch, "nl", "calls", { count: 0 })).toBe("0 gesprekken");
    expect(translate(dutch, "nl", "calls", { count: 2 })).toBe("2 gesprekken");
    expect(translate(dutch, "nl", "calls", { count: 1500 })).toBe("1.500 gesprekken");
    expect(translate(dutch, "nl", "calls", { count: 2.5 })).toBe("2,5 gesprekken");
  });

  it("leaves a placeholder it was given no value for as it is, rather than writing undefined", () => {
    expect(translate(messages, "en", "greeting")).toBe("Hello {name}");
    expect(translate(messages, "en", "greeting", { someone: "Alex" })).toBe("Hello {name}");
    // @ts-expect-error -- t() refuses a call without the parameter its text names, at compile time.
    expect(t("format.seconds")).toBe("{seconds} s");
  });

  it("answers an unknown key with the key, so the gap is visible on the page", () => {
    expect(translate(messages, "en", "nowhere")).toBe("nowhere");
  });

  it("answers in the active language, with the app's own text", () => {
    expect(t("account.language")).toBe("Language");
    expect(t("format.ago.minutes", { count: 4 })).toBe("4 min ago");
    setLocale("nl");
    expect(locale()).toBe("nl");
    expect(t("account.language")).toBe("Taal");
    expect(t("format.ago.minutes", { count: 4 })).toBe("4 min geleden");
    expect(t("format.seconds", { seconds: 4.8 })).toBe("4,8 s");
    // Each language is named in itself, whichever is active.
    expect(t("locale.name.en")).toBe("English");
    expect(t("locale.name.nl")).toBe("Nederlands");
  });

  it("formats dates and numbers with the active language's own conventions", () => {
    expect(intlTag()).toBe("en-GB");
    setLocale("nl");
    expect(intlTag()).toBe("nl-NL");
    expect((1234.5).toLocaleString(intlTag())).toBe("1.234,5");
  });
});

describe("which language to speak", () => {
  it("takes a person's own choice over their organisation's, that over the browser, and English last", () => {
    expect(resolveLocale({ choice: "nl", organisationDefault: "en", browser: ["en-GB"] })).toBe("nl");
    expect(resolveLocale({ choice: null, organisationDefault: "nl", browser: ["en-GB"] })).toBe("nl");
    expect(resolveLocale({ choice: "en", organisationDefault: "nl", browser: ["nl-NL"] })).toBe("en");
    expect(resolveLocale({ choice: null, organisationDefault: null, browser: ["nl-BE", "en"] })).toBe("nl");
    expect(resolveLocale({ browser: ["fr-FR", "de"] })).toBe("en");
    expect(resolveLocale({})).toBe("en");
  });

  it("reads a browser's list for the first language the app has, region or not", () => {
    expect(browserLocale(["nl-NL"])).toBe("nl");
    expect(browserLocale(["nl"])).toBe("nl");
    expect(browserLocale(["de-DE", "nl-BE", "en-US"])).toBe("nl");
    expect(browserLocale(["en-US", "nl"])).toBe("en");
    expect(browserLocale(["fr"])).toBeNull();
    expect(browserLocale([])).toBeNull();
  });

  it("knows a language code only when it is exactly one the app has", () => {
    expect(isLocale("nl")).toBe(true);
    expect(isLocale("en")).toBe(true);
    expect(isLocale("fr")).toBe(false);
    expect(isLocale("nl-NL")).toBe(false);
    expect(isLocale(null)).toBe(false);
  });
});
