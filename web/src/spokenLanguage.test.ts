import { describe, expect, it } from "vitest";
import { normaliseLanguageTag, spokenLanguageChoice, spokenLanguageProblem } from "./spokenLanguage";

describe("a spoken language tag", () => {
  it("is normalised to the case the server stores", () => {
    for (const [given, normal] of [
      ["en", "en"],
      ["EN", "en"],
      ["zh-hant", "zh-Hant"],
      ["en-gb", "en-GB"],
      ["es-419", "es-419"],
      ["sr-latn-rs", "sr-Latn-RS"],
      ["  nl-NL ", "nl-NL"],
    ] as const) {
      expect(normaliseLanguageTag(given), given).toBe(normal);
    }
  });

  it("refuses what the server and the table refuse", () => {
    for (const bad of ["english", "e", "en_GB", "en-", "en--GB", "en-G", "en-GBR", "en-41", "en-GB-oxendict", "x-private", "en-GB-GB"]) {
      expect(normaliseLanguageTag(bad), bad).toBeNull();
      expect(spokenLanguageProblem(bad), bad).not.toBeNull();
    }
  });

  it("treats empty as clearing the choice, and a tag as that tag", () => {
    expect(spokenLanguageProblem("")).toBeNull();
    expect(spokenLanguageProblem("   ")).toBeNull();
    expect(spokenLanguageChoice("")).toBeNull();
    expect(spokenLanguageChoice("EN-gb")).toBe("en-GB");
    expect(spokenLanguageProblem("en-GB")).toBeNull();
  });
});
