// The Advanced tab both voice-bot forms show, rendered as the browser gets it.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import served from "../api/voice-bot-audio.fixture.json";
import type { AudioSettingDescription, VoiceBotAudio, VoiceBotMedia } from "../api/types";
import { AudioSettings, VoiceBotTabs } from "./AudioSettings";

const catalogue = served as AudioSettingDescription[];

function tab(media: VoiceBotMedia, value: VoiceBotAudio, readOnly?: string): string {
  return renderToStaticMarkup(
    createElement(AudioSettings, { catalogue, media, value, onChange: () => undefined, readOnly }),
  );
}

/** The markup of one setting's row. */
function row(markup: string, setting: string): string {
  const start = markup.indexOf(`data-setting="${setting}"`);
  if (start < 0) throw new Error(`no row for ${setting}`);
  const next = markup.indexOf("data-setting=", start + 1);
  return markup.slice(start, next < 0 ? undefined : next);
}

describe("the Advanced tab", () => {
  it("shows every setting under its group, each with the preset's value and the server's help", () => {
    const markup = tab("engine_turns", {});
    for (const group of ["Echo", "Noise", "Speech detection", "Wire"]) expect(markup).toContain(group);
    for (const each of catalogue) {
      expect(markup).toContain(`data-setting="${each.setting}"`);
      expect(markup).toContain(each.describes.replace(/'/g, "&#x27;"));
    }
    expect(row(markup, "ws_vad_engine")).toContain("Preset: neural");
    expect(row(markup, "ws_sample_rate")).toContain("Preset: 16000 Hz");
    expect(row(markup, "echo_cancellation")).toContain("Preset: On");
  });

  it("marks a changed row, offers to reset it, and offers to reset the whole tab only when something changed", () => {
    const changed = tab("bot_turns", { echo_cancellation: false });
    expect(row(changed, "echo_cancellation")).toContain("changed");
    expect(row(changed, "echo_cancellation")).toContain("Reset to preset");
    expect(row(changed, "noise_suppression")).not.toContain("Reset to preset");
    expect(changed).toMatch(/<button class="btn" type="button">Reset all to preset/);
    // The control: with nothing changed the whole-tab reset is disabled.
    expect(tab("bot_turns", {})).toMatch(/<button class="btn" type="button" disabled="">Reset all to preset/);
  });

  it("disables the energy detector's settings under the neural one, and opens them under the energy one", () => {
    const neural = tab("engine_turns", {});
    expect(row(neural, "ws_vad_threshold")).toContain('disabled=""');
    expect(row(neural, "ws_vad_hangover_ms")).toContain('disabled=""');
    expect(row(neural, "ws_vad_threshold")).toContain("Applies only to the energy detector.");
    const energy = tab("engine_turns", { ws_vad_engine: "energy" });
    expect(row(energy, "ws_vad_threshold")).not.toContain('disabled=""');
    // The detector's settings while detection is off, and the echo tail while the canceller is off.
    expect(row(tab("bot_turns", {}), "ws_vad_min_speech_ms")).toContain('disabled=""');
    expect(row(tab("raw", {}), "echo_long_tail")).toContain('disabled=""');
    expect(row(tab("bot_turns", {}), "echo_long_tail")).not.toContain('disabled=""');
  });

  it("is read-only, and says why, while the operator keeps organisations to its own bot", () => {
    const locked = tab("bot_turns", { echo_cancellation: false }, "Your provider chose its own bot.");
    expect(locked).toContain("Your provider chose its own bot.");
    for (const each of catalogue) {
      expect(row(locked, each.setting)).toContain('disabled=""');
    }
    expect(locked).toMatch(/disabled="">Reset all to preset/);
    // The control: unlocked, a setting nothing gates is open.
    expect(row(tab("bot_turns", { echo_cancellation: false }), "echo_cancellation")).not.toContain('disabled=""');
  });

  it("counts the changed settings on the tab that holds them", () => {
    const tabs = (changed: number) =>
      renderToStaticMarkup(createElement(VoiceBotTabs, { tab: "general", onTab: () => undefined, changed }));
    expect(tabs(2)).toContain("2 changed");
    expect(tabs(0)).not.toContain("changed");
    expect(tabs(0)).toContain("Advanced");
  });
});
