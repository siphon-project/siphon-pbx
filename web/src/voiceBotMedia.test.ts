import { describe, expect, it } from "vitest";
import served from "./api/voice-bot-media.fixture.json";
import type { VoiceBotMediaDescription } from "./api/types";
import { mediaChoices, mediaDescribes } from "./voiceBotMedia";

// The JSON the server emitted at `/voice-bot-media`, pinned by the API test that writes this file.
const catalogue = served as VoiceBotMediaDescription[];

describe("how the media engine treats a voice bot's audio", () => {
  it("offers the settings the server serves, in its order, with its own sentence for each", () => {
    const choices = mediaChoices(catalogue);
    expect(choices.map((choice) => choice.value)).toEqual(["engine_turns", "bot_turns", "raw"]);
    for (const [index, choice] of choices.entries()) {
      expect(choice.describes).toBe(catalogue[index]?.describes);
      expect(choice.label).not.toBe("");
    }
  });

  it("prints the server's sentence for a setting, and nothing before the catalogue has loaded", () => {
    expect(mediaDescribes(catalogue, "bot_turns")).toBe(catalogue[1]?.describes);
    expect(mediaDescribes(null, "bot_turns")).toBeNull();
  });
});
