import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { setLocale } from "../i18n";
import { type LanguageChoice, LanguageDialog, languageOptions } from "./Language";

afterEach(() => setLocale("en"));

function language(chosen: LanguageChoice["chosen"], automatic: LanguageChoice["automatic"]): LanguageChoice {
  return { chosen, automatic, choose: async () => undefined };
}

describe("choosing a language", () => {
  it("offers automatic first and each language by its own name, in either language", () => {
    expect(languageOptions()).toEqual([
      { value: null, label: "Automatic" },
      { value: "en", label: "English" },
      { value: "nl", label: "Nederlands" },
    ]);
    setLocale("nl");
    expect(languageOptions().map((option) => option.label)).toEqual(["Automatisch", "English", "Nederlands"]);
  });

  it("marks the person's own choice, and says where automatic falls back to for them", () => {
    const user = renderToStaticMarkup(createElement(LanguageDialog, { language: language("nl", "user"), onClose: () => undefined }));
    expect(user).toMatch(/aria-checked="true"[^>]*><span[^>]*>Nederlands</);
    expect(user).toMatch(/aria-checked="false"[^>]*><span[^>]*>English</);
    expect(user).toContain("The organisation&#x27;s language, or else your browser&#x27;s.");

    const operator = renderToStaticMarkup(createElement(LanguageDialog, { language: language(null, "operator"), onClose: () => undefined }));
    expect(operator).toMatch(/aria-checked="true"[^>]*><span[^>]*>Automatic</);
    expect(operator).toContain("Your browser&#x27;s language.");
    expect(operator).not.toContain("organisation");
  });

  it("is written in the active language", () => {
    setLocale("nl");
    const markup = renderToStaticMarkup(createElement(LanguageDialog, { language: language(null, "user"), onClose: () => undefined }));
    expect(markup).toContain("<h2>Taal</h2>");
    expect(markup).toContain("Sluiten");
    expect(markup).toContain("De taal van de organisatie, of anders die van je browser.");
  });
});
