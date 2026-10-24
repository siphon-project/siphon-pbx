import { describe, expect, it } from "vitest";
import served from "./api/voice-bot-audio.fixture.json";
import type { AudioSettingDescription } from "./api/types";
import {
  AUDIO_GROUPS,
  applies,
  audioProblems,
  changedCount,
  effectiveAudio,
  overriding,
  presetValue,
  resetting,
  settingsIn,
  shown,
} from "./voiceBotAudio";

// The JSON the server emitted at `/voice-bot-audio`, pinned by the API test that writes this file.
const catalogue = served as AudioSettingDescription[];
const described = (setting: string) => {
  const found = catalogue.find((each) => each.setting === setting);
  if (!found) throw new Error(`the catalogue has no ${setting}`);
  return found;
};

describe("a voice bot's audio settings", () => {
  it("are grouped as the tab shows them, every setting the server serves in exactly one group", () => {
    const grouped = AUDIO_GROUPS.flatMap(({ group }) => settingsIn(catalogue, group).map((each) => each.setting));
    expect(grouped.sort()).toEqual(catalogue.map((each) => each.setting).sort());
    expect(catalogue).toHaveLength(12);
  });

  it("show each preset's value as the server serves it", () => {
    expect(presetValue(described("echo_cancellation"), "engine_turns")).toBe(true);
    expect(presetValue(described("echo_cancellation"), "raw")).toBe(false);
    expect(presetValue(described("ws_vad_engine"), "engine_turns")).toBe("neural");
    expect(shown(described("ws_sample_rate"), 16000)).toBe("16000 Hz");
    expect(shown(described("noise_suppression"), false)).toBe("Off");
  });

  it("run the bot's own value where it set one and the preset's otherwise", () => {
    const running = effectiveAudio(catalogue, "bot_turns", { echo_cancellation: false });
    expect(running.echo_cancellation).toBe(false);
    expect(running.ws_sample_rate).toBe(16000);
    expect(running.noise_suppression).toBe(false);
  });

  it("disable what does nothing with the others as they stand", () => {
    // The energy detector's two are disabled under the neural detector, and open under the energy one.
    const neural = effectiveAudio(catalogue, "engine_turns", {});
    expect(applies(described("ws_vad_threshold"), neural)).toBe(false);
    expect(applies(described("ws_vad_hangover_ms"), neural)).toBe(false);
    const energy = effectiveAudio(catalogue, "engine_turns", { ws_vad_engine: "energy" });
    expect(applies(described("ws_vad_threshold"), energy)).toBe(true);
    // The detector's own settings while detection is off, and barge-in turning it on.
    const quiet = effectiveAudio(catalogue, "bot_turns", {});
    expect(applies(described("ws_vad_min_speech_ms"), quiet)).toBe(false);
    expect(applies(described("ws_vad_min_speech_ms"), effectiveAudio(catalogue, "bot_turns", { ws_barge_in: true }))).toBe(true);
    // The echo tail while the canceller is off, and on.
    expect(applies(described("echo_long_tail"), effectiveAudio(catalogue, "raw", {}))).toBe(false);
    expect(applies(described("echo_long_tail"), effectiveAudio(catalogue, "bot_turns", {}))).toBe(true);
    // A setting nothing else gates is always open.
    expect(applies(described("echo_cancellation"), quiet)).toBe(true);
  });

  it("are changed one at a time and reset one at a time or all at once", () => {
    const changed = overriding(overriding({}, "echo_cancellation", false), "ws_vad_hangover_ms", 300);
    expect(changed).toEqual({ echo_cancellation: false, ws_vad_hangover_ms: 300 });
    expect(changedCount(changed)).toBe(2);
    expect(resetting(changed, "echo_cancellation")).toEqual({ ws_vad_hangover_ms: 300 });
    expect(changedCount({})).toBe(0);
  });

  it("say a number out of the server's bounds before it is sent, and nothing about one inside them", () => {
    expect(audioProblems(catalogue, { ws_sample_rate: 44100 })[0]).toContain("ws_sample_rate");
    expect(audioProblems(catalogue, { ws_vad_min_speech_ms: 5000 })[0]).toContain("ws_vad_min_speech_ms");
    expect(audioProblems(catalogue, { ws_sample_rate: 24000, ws_vad_min_speech_ms: 80 })).toEqual([]);
  });
});
