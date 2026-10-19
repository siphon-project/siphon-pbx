import { describe, expect, it } from "vitest";
import served from "./api/voice-bot-contexts.fixture.json";
import type { VoiceBotContextDescription } from "./api/types";
import { contextChoices, contextSends } from "./voiceBotContext";

// The JSON the server emitted at `/voice-bot-contexts`, pinned by the API test that writes this file.
const catalogue = served as VoiceBotContextDescription[];

describe("what a voice bot is told about a call", () => {
  it("offers the settings the server serves, in its order, with its own sentence for each", () => {
    const choices = contextChoices(catalogue);
    expect(choices.map((choice) => choice.value)).toEqual(["none", "organisation", "full"]);
    for (const [index, choice] of choices.entries()) {
      expect(choice.sends).toBe(catalogue[index]?.sends);
      expect(choice.label).not.toBe("");
    }
  });

  it("prints the server's sentence for a setting, and nothing before the catalogue has loaded", () => {
    expect(contextSends(catalogue, "full")).toBe(catalogue[2]?.sends);
    expect(contextSends(catalogue, "full")).toContain("withheld");
    expect(contextSends(null, "full")).toBeNull();
  });
});
