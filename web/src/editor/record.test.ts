import { describe, expect, it } from "vitest";
import { blockInfo, newBlock } from "../flow/catalogue";
import type { Block, Flow } from "../flow/model";
import { portLabel, ports } from "../flow/model";
import type { Directory } from "../directory";
import { pickResource, resourceKind } from "./drawer";
import { blockParams, blockTitle } from "./summary";
import { recordingSummary } from "../pages/Calls";

const directory: Directory = {
  loaded: true,
  extensions: [],
  prompts: [
    {
      id: "notice",
      name: "Recording notice",
      duration_ms: 3000,
      sample_rate: 8000,
      channels: 1,
      size_bytes: 48_044,
      created_at: "2026-10-04T10:00:00Z",
    },
  ],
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

const record = (announcement: string | null): Block => ({
  type: "record_call",
  announcement,
  max_secs: 3600,
});

describe("a Record block", () => {
  it("is in the message family, beside voicemail, because nothing about it leaves the machine", () => {
    const info = blockInfo("record_call");
    // Not the voice-AI family: what those have in common is that they send part of the call away. A
    // recording is kept here and goes nowhere, so putting it there would be a tint that lies.
    expect(info.family).toBe("message");
    expect(info.name).toBe("Record");
    expect(info.icon).toBe("record");
  });

  it("starts with no notice, because whether one is needed is not a question a PBX can answer", () => {
    expect(newBlock("record_call", {})).toEqual({
      type: "record_call",
      announcement: null,
      max_secs: 3600,
    });
  });

  it("has a next port and a failed port, and the failed one says what it means HERE", () => {
    expect(ports(record(null))).toEqual(["next", "failed"]);
    // The shared default for `failed` is the transcript's wording, so this block has to say its own or
    // an author wiring it would read "not transcribed" on a step that records.
    expect(portLabel(record(null), "failed")).toBe("not recorded");
    expect(portLabel({ type: "transcribe", summarise: false }, "failed")).toBe("not transcribed");
    expect(portLabel(record(null), "next")).toBe("next");
  });

  it("says on the canvas whether the parties are told, and that it answers the call", () => {
    expect(blockTitle(record(null), directory)).toBe("Record");
    expect(blockTitle(record("notice"), directory)).toBe("Record, after a notice");
    expect(blockParams(record(null), directory)).toEqual([
      "the parties are not told",
      "answers the call",
    ]);
    expect(blockParams(record("notice"), directory)).toEqual([
      "the parties are told first",
      "answers the call",
    ]);
  });

  it("can have its notice made in the drawer, as every other prompt field can", () => {
    expect(resourceKind("announcement")).toBe("prompt");
    const flow: Flow = {
      name: "Recorded line",
      nodes: [{ id: "tape", position: { x: 0, y: 0 }, block: record(null) }],
      edges: [],
    };
    const picked = pickResource(flow, "tape", "announcement", "notice");
    expect(picked.nodes[0]?.block).toEqual(record("notice"));
    // A field a block does not have leaves the flow alone rather than throwing.
    expect(pickResource(flow, "tape", "queue", "anything")).toBe(flow);
  });
});

describe("how a recorded call's parts read", () => {
  const part = (position: number, duration_ms: number) => ({
    call_id: "c",
    position,
    started_at: "2026-10-04T10:00:00Z",
    duration_ms,
    bytes: duration_ms * 4,
    format: "ogg_opus" as const,
    channels: 2,
  });

  it("is just the length when there is one part", () => {
    expect(recordingSummary([part(1, 65_000)])).toBe("1:05");
  });

  /** The part count is said out loud on purpose. A recording in two parts is NOT one continuous file:
   *  there is a gap of about a second where the call was being bridged, and somebody listening for
   *  something said at that moment needs to know it may not be there. */
  it("adds the part count when there is more than one, because the parts are not continuous", () => {
    expect(recordingSummary([part(1, 5_000), part(2, 60_000)])).toBe("1:05 in 2 parts");
  });

  /** The panel is not rendered at all for no parts, so this only has to be a sane string rather than a
   *  designed one. Asserted so a change to how durations are formatted does not turn it into "NaN". */
  it("is a sane length for no parts, which the panel never renders anyway", () => {
    expect(recordingSummary([])).toBe("0 s");
  });
});
