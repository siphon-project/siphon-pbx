import { describe, expect, it } from "vitest";

import type { SiprecView } from "./api/types";
import { describeSiprec, rowsOf, sourcesProblem, toSettings } from "./siprec";

// The shape the server answered GET /api/v1/siprec with in the API test, one network listed.
const stored: SiprecView = {
  enabled: true,
  sources: [{ network: "198.51.100.0/24", note: "recorder", created_at: "2026-11-19T12:00:00Z" }],
  organisations_may_manage_their_own: false,
};

describe("sourcesProblem", () => {
  it("accepts distinct networks, and no networks at all", () => {
    expect(sourcesProblem([{ network: "198.51.100.0/24", note: "" }, { network: "192.0.2.7", note: "" }])).toBeNull();
    expect(sourcesProblem([])).toBeNull();
  });

  it("refuses a blank row and a network listed twice, each beside the accepted form above", () => {
    expect(sourcesProblem([{ network: "  ", note: "x" }])).toMatch(/needs a network/);
    expect(
      sourcesProblem([
        { network: "192.0.2.0/24", note: "" },
        { network: " 192.0.2.0/24 ", note: "" },
      ]),
    ).toMatch(/listed twice/);
  });
});

describe("toSettings and rowsOf", () => {
  it("round-trips a stored view through the form, trimming what was typed", () => {
    expect(toSettings(true, rowsOf(stored))).toEqual({
      enabled: true,
      sources: [{ network: "198.51.100.0/24", note: "recorder" }],
    });
    expect(toSettings(false, [{ network: " 192.0.2.7 ", note: " sbc " }])).toEqual({
      enabled: false,
      sources: [{ network: "192.0.2.7", note: "sbc" }],
    });
  });
});

describe("describeSiprec", () => {
  it("says a switched-on organisation with no network still refuses, which is the trap", () => {
    expect(describeSiprec({ enabled: true, sources: [] }, "office.test")).toMatch(/still refused/);
    expect(describeSiprec({ enabled: true, sources: [] }, "office.test")).toContain("office.test");
  });

  it("says off is off, and on with a network records", () => {
    expect(describeSiprec({ enabled: false, sources: stored.sources })).toMatch(/^Off/);
    expect(describeSiprec(stored)).toMatch(/^On: .*the one network/);
  });
});
