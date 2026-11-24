import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import fixture from "./api/storage.fixture.json";
import type { StorageView as StorageViewData } from "./api/types";
import { StorageView } from "./operator/Storage";
import { dueNote, formatBytes, oldestNote, storageKindLabel, windowsNote } from "./storage";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the Storage page reading nothing.
const before = fixture.before as StorageViewData;
const measured = fixture.measured as StorageViewData;
const NOW = new Date("2026-09-20T10:00:00Z");

const render = (view: StorageViewData) => renderToStaticMarkup(createElement(StorageView, { view, now: NOW }));

describe("formatBytes", () => {
  it("is readable at every size and exact below a kilobyte", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(5)).toBe("5 B");
    expect(formatBytes(1023)).toBe("1023 B");
    expect(formatBytes(1024)).toBe("1.0 KB");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(10 * 1024 * 1024)).toBe("10 MB");
    expect(formatBytes(3 * 1024 ** 3)).toBe("3.0 GB");
    expect(formatBytes(1024 ** 4 * 2.5)).toBe("2.5 TB");
  });
});

describe("what the policy says beside a value", () => {
  it("names each window, both of voicemail's, and a kind kept for ever", () => {
    const voicemail = measured.organisations[0]!.kinds.find((kind) => kind.kind === "voicemail")!;
    expect(windowsNote(voicemail)).toBe("heard 30 days, not yet heard 60 days");
    const history = measured.organisations[0]!.kinds.find((kind) => kind.kind === "call_history")!;
    expect(windowsNote(history)).toBe("kept for ever");
    // Recordings have no rule in the fixture's policy but fall back to the configured window.
    const recordings = measured.organisations[0]!.kinds.find((kind) => kind.kind === "recordings")!;
    expect(windowsNote(recordings)).toBe("30 days");
    expect(windowsNote({ ...recordings, retention: [{ kind: "recordings", effective: { state: "held" } }] })).toBe(
      "held, nothing is deleted",
    );
    expect(
      windowsNote({ ...recordings, retention: [{ kind: "recordings", effective: { state: "days", days: 1, clamped: false } }] }),
    ).toBe("1 day");
  });

  it("says the next sweep will delete what is older than the longest window, and nothing otherwise", () => {
    const voicemail = measured.organisations[0]!.kinds.find((kind) => kind.kind === "voicemail")!;
    // The oldest message arrived 3 days before the page was read: inside both windows.
    expect(dueNote(voicemail, new Date("2026-09-19T10:00:00Z"))).toBeNull();
    // 60+ days on, it is past the longest window.
    expect(dueNote(voicemail, new Date("2026-11-20T10:00:00Z"))).toBe("the next sweep deletes the oldest");
    // The controls: a kind kept for ever or held says nothing however old, and nor does one that holds nothing.
    const forever = { ...voicemail, retention: [{ kind: "voicemail_heard" as const, effective: { state: "forever" as const } }] };
    expect(dueNote(forever, new Date("2030-01-01T00:00:00Z"))).toBeNull();
    const held = { ...voicemail, retention: [{ kind: "voicemail_heard" as const, effective: { state: "held" as const } }] };
    expect(dueNote(held, new Date("2030-01-01T00:00:00Z"))).toBeNull();
    const recordings = measured.organisations[0]!.kinds.find((kind) => kind.kind === "recordings")!;
    expect(dueNote(recordings, new Date("2030-01-01T00:00:00Z"))).toBeNull();
    expect(dueNote({ ...voicemail, oldest_at: null }, new Date("2030-01-01T00:00:00Z"))).toBeNull();
  });

  it("gives the age of the oldest item, and a dash when there is none", () => {
    expect(oldestNote("2026-09-16T15:28:00Z", NOW)).toBe("3 days");
    expect(oldestNote("2026-09-20T09:00:00Z", NOW)).toBe("today");
    expect(oldestNote("2026-09-19T09:00:00Z", NOW)).toBe("1 day");
    expect(oldestNote(null, NOW)).toBe("none");
  });

  it("labels every kind the API can name", () => {
    expect(measured.totals.map((total) => storageKindLabel(total.kind))).toEqual([
      "Recorded audio",
      "Voicemail",
      "Transcripts",
      "Call history",
      "Audit log",
      "SIP traces",
    ]);
  });
});

describe("the Storage page", () => {
  it("says nothing has been measured yet, and lists no sizes, before the first measurement", () => {
    const markup = render(before);
    expect(markup).toContain("Nothing measured yet");
    expect(markup).not.toContain("<table");
    expect(markup).not.toContain("0 B");
  });

  it("shows each organisation's own figures beside the deployment's, with the window beside each", () => {
    const markup = render(measured);
    expect(markup).not.toContain("Nothing measured yet");
    expect(markup).toContain("Example Office");
    expect(markup).toContain("Deployment");
    // The voicemail row: 5 bytes in one message, 3 days old, with both windows.
    const row = markup.match(/<tr[^>]*>(?:(?!<\/tr>).)*Voicemail(?:(?!<\/tr>).)*<\/tr>/gs)?.[0] ?? "";
    expect(row).toContain("5 B");
    expect(row).toContain("3 days");
    expect(row).toContain("heard 30 days, not yet heard 60 days");
    // Numbers are set in the tabular face.
    expect(row).toContain('class="mono');
  });

  it("marks a held organisation, and not one that is not", () => {
    const held: StorageViewData = {
      ...measured,
      organisations: measured.organisations.map((organisation) => ({ ...organisation, held: true })),
    };
    expect(render(held)).toContain("Legal hold");
    expect(render(measured)).not.toContain("Legal hold");
  });
});
