// What a Transcribe block says about itself, on the canvas and in its form.
//
// The catalogue entry and the port list are held to the Rust model by the shared fixtures, so they are
// not repeated here. What is here is the part that is only the browser's: that somebody reading a flow
// they did not draw can see, without opening the block, that it sends the call's audio away — and that
// the summary reads as the separate decision it is.

import { describe, expect, it } from "vitest";
import { blockInfo, newBlock } from "../flow/catalogue";
import type { Block } from "../flow/model";
import { portLabel, ports } from "../flow/model";
import type { Directory } from "../directory";
import { blockParams, blockTitle } from "./summary";

/// A Transcribe block names nothing outside the flow, so an empty directory is the whole fixture it
/// needs — which is itself worth asserting, since a block that needed one would read differently here.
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
  voiceBots: [],
  announcementEndpoints: [],
  providedVoiceBot: [],
  providedAnnouncementEndpoint: [],
  flows: [],
  transferDestinations: [],
};

const transcribe = (summarise: boolean): Block => ({ type: "transcribe", summarise });

describe("a Transcribe block", () => {
  it("is in the voice AI family, which is the tint that says it sends something away", () => {
    const info = blockInfo("transcribe");
    expect(info.family).toBe("voice_ai");
    expect(info.name).toBe("Transcribe");
    // A line icon, never an emoji: the icon is a name the Icon component draws as SVG.
    expect(info.icon).toBe("transcript");
  });

  it("starts with the summary off, because that is a second provider and a second decision", () => {
    expect(newBlock("transcribe", {})).toEqual({ type: "transcribe", summarise: false });
  });

  it("has a next port and a failed port, and the failed one is named for what it means", () => {
    expect(ports(transcribe(false))).toEqual(["next", "failed"]);
    // "failed" would read as the call failing, which is exactly what it is not.
    expect(portLabel(transcribe(false), "failed")).toBe("not transcribed");
    expect(portLabel(transcribe(false), "next")).toBe("next");
  });

  it("says on the canvas that the call's audio leaves, and says more when a summary is on", () => {
    expect(blockTitle(transcribe(false), directory)).toBe("Transcribe");
    expect(blockTitle(transcribe(true), directory)).toBe("Transcribe and summarise");
    // The disclosure is on the block itself, not only inside the form.
    expect(blockParams(transcribe(false), directory)).toEqual(["call audio leaves"]);
    expect(blockParams(transcribe(true), directory)).toEqual(["call audio and transcript leave"]);
  });
});
