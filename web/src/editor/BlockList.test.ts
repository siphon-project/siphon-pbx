import { describe, expect, it } from "vitest";
import { CATALOGUE } from "../flow/catalogue";
import type { Flow } from "../flow/model";
import { blockGroups, hasEntry, mayAdd } from "./BlockList";

function types(groups: ReturnType<typeof blockGroups>): [string, string[]][] {
  return groups.map(([family, entries]) => [family, entries.map((entry) => entry.type)]);
}

describe("the list of blocks to add", () => {
  it("lists every block under its family, in catalogue order", () => {
    const groups = blockGroups("");
    expect(groups.map(([family]) => family)).toEqual(["start", "route", "prompt", "people", "message", "voice_ai", "end"]);
    expect(groups.flatMap(([, entries]) => entries)).toEqual(CATALOGUE);
  });

  it("keeps the blocks whose name holds the search, in any case", () => {
    expect(types(blockGroups("RING"))).toEqual([["people", ["ring_extension", "ring_group"]]]);
    expect(blockGroups("nothing is called this")).toEqual([]);
  });

  it("leaves out the entry blocks when the block is for a cable, since nothing may lead to one", () => {
    const groups = blockGroups("", { withInput: true });
    expect(groups.flatMap(([, entries]) => entries)).toEqual(
      CATALOGUE.filter((entry) => entry.type !== "inbound" && entry.type !== "outbound"),
    );
    expect(groups.map(([family]) => family)).not.toContain("start");
  });

  it("leaves out the entry blocks once the flow has one, since a flow starts at exactly one", () => {
    const groups = blockGroups("", { withoutEntry: true });
    expect(groups.flatMap(([, entries]) => entries)).toEqual(
      CATALOGUE.filter((entry) => entry.type !== "inbound" && entry.type !== "outbound"),
    );
    // The rest of the palette is still there, so the option narrows rather than empties it.
    expect(groups.map(([family]) => family)).toEqual(["route", "prompt", "people", "message", "voice_ai", "end"]);
  });
});

describe("adding a block to a flow", () => {
  const inbound: Flow = {
    name: "Main line",
    nodes: [{ id: "in", position: { x: 0, y: 0 }, block: { type: "inbound", numbers: [], ranges: [], catch_all: false } }],
    edges: [],
  };
  const outbound: Flow = { name: "Calls out", nodes: [{ id: "out", position: { x: 0, y: 0 }, block: { type: "outbound" } }], edges: [] };
  const empty: Flow = { name: "New", nodes: [], edges: [] };

  it("knows whether the flow already has the block its calls start at", () => {
    expect(hasEntry(inbound)).toBe(true);
    expect(hasEntry(outbound)).toBe(true);
    expect(hasEntry(empty)).toBe(false);
  });

  it("refuses a second entry block, of either direction, so an inbound flow cannot gain an outbound one", () => {
    expect(mayAdd(inbound, "outbound")).toBe(false);
    expect(mayAdd(inbound, "inbound")).toBe(false);
    expect(mayAdd(outbound, "inbound")).toBe(false);
  });

  it("still adds an entry block to a flow without one, and any other block to a flow with one", () => {
    expect(mayAdd(empty, "inbound")).toBe(true);
    expect(mayAdd(empty, "outbound")).toBe(true);
    expect(mayAdd(inbound, "hang_up")).toBe(true);
    expect(mayAdd(outbound, "dial_out")).toBe(true);
  });
});
