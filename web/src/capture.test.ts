import { describe, expect, it } from "vitest";
import type { Attributed, ExchangeKind, ExchangeSummary } from "./api/types";
import { KINDS, exchangeLength, hasLength, kindIcon, kindLabel, kindTone, whose, whoseSentence } from "./capture";

const EVERY_KIND: ExchangeKind[] = ["call", "registration", "keepalive", "subscription", "other", "media"];

function exchange(kind: ExchangeKind, seconds: number): ExchangeSummary {
  return {
    attributed: null,
    call_id: "0_4104018666@192.0.2.50",
    kind,
    method: kind === "media" ? null : "REGISTER",
    started_at: "2026-09-27T11:06:21.000Z",
    ended_at: new Date(Date.parse("2026-09-27T11:06:21.000Z") + seconds * 1000).toISOString(),
    packets: 2,
    sip_packets: 2,
    rtcp_packets: 0,
    first_line: "REGISTER sip:pbx.example.test:5061",
    source_address: "198.51.100.77",
    destination_address: "192.0.2.1",
    nodes: ["siphon-sip"],
  };
}

const ours: Attributed = {
  organisation_id: "11111111-1111-4111-8111-111111111111",
  organisation: "Example Office",
  extension: null,
  trunk: null,
  by_flow: false,
};

describe("what a captured exchange is", () => {
  it("names every kind, with a tint and an icon for each", () => {
    for (const kind of EVERY_KIND) {
      expect(kindLabel(kind), kind).toBeTruthy();
      expect(kindTone(kind), kind).toMatch(/^t-/);
      expect(kindIcon(kind), kind).toBeTruthy();
    }
    expect(kindLabel("registration")).toBe("registration");
    expect(kindLabel("media")).toBe("media only");
  });

  it("offers each kind to filter by, and everything", () => {
    expect(KINDS.map((entry) => entry.value)).toEqual(["call", "registration", "subscription", "other", null]);
  });

  // A keepalive is dropped before it is stored, so a filter for one could only ever answer "nothing
  // captured" — and its empty state sent the reader to check their HEP settings over traffic that was
  // working exactly as intended. The kind itself stays, because a row captured by an older release
  // still reads back as one; it is only not something to go looking for.
  it("does not offer a filter for a kind that can no longer be captured", () => {
    expect(KINDS.map((entry) => entry.value)).not.toContain("keepalive");
    expect(kindLabel("keepalive")).toBe("keepalive");
  });

  // The complaint this comes from: a REGISTER listed with a length of 0.0 s read as a call that failed
  // instantly. A request and its answer have no length worth showing.
  it("gives a length only to what has one", () => {
    expect(hasLength("call")).toBe(true);
    expect(hasLength("media")).toBe(true);
    for (const kind of ["registration", "keepalive", "subscription", "other"] as ExchangeKind[]) {
      expect(hasLength(kind), kind).toBe(false);
      expect(exchangeLength(exchange(kind, 0)), kind).toBeNull();
    }
    expect(exchangeLength(exchange("call", 12))).toBe("12 s");
  });
});

describe("whose a captured exchange is", () => {
  it("says nobody for traffic that names no organisation, without guessing at one", () => {
    expect(whose(null)).toEqual({ organisation: null, peer: null });
    expect(whoseSentence(null)).toContain("no organisation");
  });

  it("names the extension a registration bound", () => {
    const attributed: Attributed = { ...ours, extension: { id: "202", name: "Sam Carter" } };
    expect(whose(attributed)).toEqual({ organisation: "Example Office", peer: "extension 202" });
    expect(whoseSentence(attributed)).toBe("Extension 202 of Example Office.");
  });

  it("names the trunk a keepalive crossed", () => {
    const attributed: Attributed = { ...ours, trunk: { id: "33333333-3333-4333-8333-333333333333", name: "Carrier" } };
    expect(whose(attributed).peer).toBe("trunk Carrier");
    expect(whoseSentence(attributed)).toBe("Trunk Carrier of Example Office.");
  });

  it("names both ends of a call a carrier delivered to an extension", () => {
    const attributed: Attributed = {
      ...ours,
      extension: { id: "202", name: "Sam Carter" },
      trunk: { id: "33333333-3333-4333-8333-333333333333", name: "Carrier" },
      by_flow: true,
    };
    expect(whose(attributed).peer).toBe("extension 202 · trunk Carrier");
  });

  it("says a trunk since deleted is gone rather than showing an identifier", () => {
    const attributed: Attributed = { ...ours, trunk: { id: "33333333-3333-4333-8333-333333333333", name: null } };
    expect(whose(attributed).peer).toBe("trunk since deleted");
  });

  // A flow taking the call is the older answer and still the only one for a call from a phone that no
  // trunk and no address-of-record of ours names.
  it("falls back to the flow that took the call, then to the SIP domain", () => {
    expect(whoseSentence({ ...ours, by_flow: true })).toBe("A flow of Example Office took this call.");
    expect(whoseSentence(ours)).toBe("Addressed to Example Office's SIP domain, naming no extension or trunk of it.");
  });
});
