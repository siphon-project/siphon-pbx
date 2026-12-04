import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import page from "./api/recordings.fixture.json";
import type { RecordingPage } from "./api/types";
import { RecordingDetail, RecordingTable } from "./pages/Recordings";
import {
  NO_FILTER,
  callLink,
  directionLabel,
  formatLabel,
  callPartFileName,
  recordingFileName,
  recordingsQuery,
  sourceLabel,
  storage,
} from "./recordings";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field
// renamed on one side fails here.
const served = page as RecordingPage;
const recording = served.recordings[0]!;

describe("a page of recordings as the server sends it", () => {
  it("carries the recording, its call and the cursor for the next page", () => {
    expect(served.next).toBe("CURSOR");
    expect(Object.keys(recording).sort()).toEqual([
      "bytes",
      "call",
      "channels",
      "duration_ms",
      "format",
      "id",
      "position",
      "source",
      "started_at",
    ]);
    expect(Object.keys(recording.call).sort()).toEqual([
      "called_number",
      "caller_name",
      "caller_number",
      "direction",
      "duration_ms",
      "ended_at",
      "id",
      "sip_call_id",
      "siprec_selected_by",
      "siprec_source",
      "started_at",
    ]);
    expect(directionLabel(recording.call.direction)).toBe("In");
    expect(sourceLabel(recording.source)).toBe("This PBX");
    expect(formatLabel(recording.format, recording.channels)).toBe("WAV, mono");
  });
});

describe("recordingsQuery", () => {
  it("asks for a page and nothing else when nothing is filtered", () => {
    expect(recordingsQuery(NO_FILTER)).toBe("?limit=50");
  });

  it("sends the from day's midnight, the day after the to day, the source and the cursor", () => {
    const query = new URLSearchParams(recordingsQuery({ from: "2026-10-01", to: "2026-10-03", source: "own" }, "abc", 10));
    expect(query.get("limit")).toBe("10");
    expect(query.get("from")).toBe(new Date(2026, 9, 1).toISOString());
    // The whole of the 3rd: the API's `to` is exclusive.
    expect(query.get("to")).toBe(new Date(2026, 9, 4).toISOString());
    expect(query.get("source")).toBe("own");
    expect(query.get("cursor")).toBe("abc");
  });

  it("leaves out a date that is not one", () => {
    expect(recordingsQuery({ from: "yesterday", to: "", source: "" })).toBe("?limit=50");
  });
});

describe("naming a recording", () => {
  it("saves it with the extension of its format", () => {
    expect(recordingFileName({ id: "r1", format: "wav" })).toBe("recording-r1.wav");
    expect(recordingFileName({ id: "r1", format: "ogg_opus" })).toBe("recording-r1.ogg");
  });

  it("names each part of a call's recording for the format it was stored as", () => {
    expect(callPartFileName("c1", { position: 1, format: "ogg_opus" })).toBe("call-c1-part-1.ogg");
    expect(callPartFileName("c1", { position: 2, format: "wav" })).toBe("call-c1-part-2.wav");
  });

  it("says the format and channels in words", () => {
    expect(formatLabel("ogg_opus", 2)).toBe("Ogg Opus, stereo");
    expect(formatLabel("wav", 4)).toBe("WAV, 4 channels");
    expect(directionLabel("outbound")).toBe("Out");
    // A recording session another PBX sent says nothing of direction, and none is made up for it.
    expect(directionLabel(null)).toBe("Not known");
    expect(directionLabel("internal")).toBe("Internal");
    expect(sourceLabel("siprec")).toBe("SIPREC");
    expect(storage(24044)).toBe("23 KB");
    expect(storage(3 * 1024 * 1024)).toBe("3.0 MB");
  });

  it("links to its call by Call-ID and id", () => {
    const link = new URL(callLink(recording), "http://office.test");
    expect(link.pathname).toBe("/calls");
    expect(link.searchParams.get("call_id")).toBe("newer@example.invalid");
    expect(link.searchParams.get("open")).toBe(recording.call.id);
  });
});

describe("the Recordings page", () => {
  it("lists each recording with its call", () => {
    const html = renderToStaticMarkup(
      createElement(RecordingTable, { recordings: served.recordings, selected: null, onSelect: () => undefined }),
    );
    expect(html).toContain("+15550142 → +15550100");
    expect(html).toContain("Test Caller");
  });

  it("says which address recorded a session that named nobody, and keeps the old words without one", () => {
    const named = (siprecSource: string | null) => ({
      ...recording,
      source: "siprec" as const,
      call: { ...recording.call, caller_number: "", called_number: "", siprec_source: siprecSource },
    });
    const table = (siprecSource: string | null) =>
      renderToStaticMarkup(
        createElement(RecordingTable, { recordings: [named(siprecSource)], selected: null, onSelect: () => undefined }),
      );
    expect(table("192.0.2.20")).toContain("recorded by 192.0.2.20");
    expect(table(null)).toContain("recorded by another PBX");
    expect(table(null)).not.toContain("recorded by 192.0.2.20");
  });

  it("offers the player, the download and the call", () => {
    const html = renderToStaticMarkup(createElement(RecordingDetail, { recording, viewing: false }));
    expect(html).toContain(`src="/api/v1/recordings/${recording.id}/audio"`);
    expect(html).toContain(`download="recording-${recording.id}.wav"`);
    expect(html).toContain("Open the call");
  });

  it("offers an operator acting as the organisation the call but not the audio", () => {
    const html = renderToStaticMarkup(createElement(RecordingDetail, { recording, viewing: true }));
    expect(html).not.toContain("<audio");
    expect(html).not.toContain("download=");
    expect(html).toContain("Open the call");
    expect(html).toContain("WAV, mono");
  });
});
