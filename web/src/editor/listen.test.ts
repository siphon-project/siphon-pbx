// What a Listen block says about itself, on the canvas and in its form.
//
// The catalogue entry and the port list are held to the Rust model by the shared fixtures. What is here is
// the part that is only the browser's: that a flow read by somebody who did not draw it shows that the
// call's audio is streamed away, to which bot, and in what shape; and that the form cannot make a block
// the validator would refuse.

import { describe, expect, it } from "vitest";
import { blockInfo, newBlock } from "../flow/catalogue";
import type { Block } from "../flow/model";
import { LISTEN_SAMPLE_RATES, portLabel, ports } from "../flow/model";
import type { Directory } from "../directory";
import { blockParams, blockTitle } from "./summary";

const directory: Directory = {
  loaded: true,
  extensions: [],
  prompts: [],
  mailboxes: [],
  schedules: [],
  toggles: [],
  featureCodes: [],
  queues: [],
  trunks: [],
  numbers: [],
  voiceBots: [{ id: "bot-1", name: "Keyword listener" } as Directory["voiceBots"][number]],
  announcementEndpoints: [],
  providedVoiceBot: [],
  providedAnnouncementEndpoint: [],
  flows: [],
  transferDestinations: [],
};

const listen = (overrides: Partial<Extract<Block, { type: "listen" }>> = {}): Block => ({
  type: "listen",
  bot: "bot-1",
  direction: "both",
  channels: "stereo",
  sample_rate: 16000,
  ...overrides,
});

describe("a Listen block", () => {
  it("is in the voice AI family, which is the tint that says it sends something away", () => {
    const info = blockInfo("listen");
    expect(info.family).toBe("voice_ai");
    expect(info.name).toBe("Listen");
    expect(info.icon).toBe("listen");
  });

  it("starts naming no bot and streaming both parties in stereo at a rate the engine takes", () => {
    const block = newBlock("listen", {});
    expect(block).toEqual({ type: "listen", bot: null, direction: "both", channels: "stereo", sample_rate: 16000 });
    expect(LISTEN_SAMPLE_RATES).toContain(16000);
    // Every offered rate is one the engine takes: a multiple of 1000, from 8000 to 48000.
    for (const rate of LISTEN_SAMPLE_RATES) {
      expect(rate % 1000).toBe(0);
      expect(rate).toBeGreaterThanOrEqual(8000);
      expect(rate).toBeLessThanOrEqual(48000);
    }
  });

  it("has a next port and a failed port, and the failed one is named for what it means", () => {
    expect(ports(listen())).toEqual(["next", "failed"]);
    expect(portLabel(listen(), "failed")).toBe("not listened to");
    expect(portLabel(listen(), "next")).toBe("next");
  });

  it("says on the canvas which bot, whose audio, in what shape, and that the call's audio leaves", () => {
    expect(blockTitle(listen(), directory)).toBe("Listen");
    expect(blockParams(listen(), directory)).toEqual([
      "Keyword listener",
      "both parties, stereo, 16 kHz",
      "call audio streams out",
    ]);
    expect(blockParams(listen({ direction: "callee", channels: "mono", sample_rate: 48000 }), directory)).toEqual([
      "Keyword listener",
      "the callee, mono, 48 kHz",
      "call audio streams out",
    ]);
  });

  it("says plainly when it names no bot, rather than leaving the line blank", () => {
    expect(blockParams(listen({ bot: null }), directory)[0]).toBe("no bot named");
  });
});
