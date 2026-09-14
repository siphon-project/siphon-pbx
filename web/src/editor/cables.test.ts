import { describe, expect, it } from "vitest";
import type { Flow } from "../flow/model";
import { looseCable, placeBlock, wire } from "./cables";

function flow(): Flow {
  return {
    name: "Main line",
    nodes: [
      { id: "inbound", position: { x: 40, y: 40 }, block: { type: "inbound", numbers: ["+15550100"] } },
      { id: "hours", position: { x: 248, y: 40 }, block: { type: "time_schedule", schedule: "office" } },
      { id: "hang-up", position: { x: 456, y: 40 }, block: { type: "hang_up" } },
    ],
    edges: [
      { from: "inbound", port: "next", to: "hours" },
      { from: "hours", port: "inside", to: "hang-up" },
    ],
  };
}

describe("plugging a cable into a block", () => {
  it("adds the cable, replacing the one the port already had", () => {
    expect(wire(flow(), { node: "hours", port: "outside" }, "hang-up").edges).toEqual([
      ...flow().edges,
      { from: "hours", port: "outside", to: "hang-up" },
    ]);
    expect(wire(flow(), { node: "inbound", port: "next" }, "hang-up").edges).toEqual([
      { from: "hours", port: "inside", to: "hang-up" },
      { from: "inbound", port: "next", to: "hang-up" },
    ]);
  });
});

describe("a block picked for a cable", () => {
  it("is placed where asked, with the cable from a port that had none plugged into it", () => {
    const placed = placeBlock(flow(), { type: "announcement", prompt: "closed" }, { x: 480, y: 180 }, {
      node: "hours",
      port: "outside",
    });
    expect(placed.id).toBe("announcement");
    expect(placed.flow.nodes).toEqual([
      ...flow().nodes,
      { id: "announcement", position: { x: 480, y: 180 }, block: { type: "announcement", prompt: "closed" } },
    ]);
    expect(placed.flow.edges).toEqual([...flow().edges, { from: "hours", port: "outside", to: "announcement" }]);
  });

  it("takes over a port that was already wired, and leaves the block it led to in place", () => {
    const placed = placeBlock(flow(), { type: "voicemail", mailbox: "main" }, { x: 480, y: 40 }, {
      node: "hours",
      port: "inside",
    });
    expect(placed.flow.edges).toEqual([
      { from: "inbound", port: "next", to: "hours" },
      { from: "hours", port: "inside", to: "voicemail" },
    ]);
    expect(placed.flow.nodes.map((node) => node.id)).toEqual(["inbound", "hours", "hang-up", "voicemail"]);
  });

  it("gets an id no block has, so the cable reaches the new block and not one of the same kind", () => {
    const placed = placeBlock(flow(), { type: "hang_up" }, { x: 480, y: 180 }, { node: "hours", port: "holiday" });
    expect(placed.id).toBe("hang-up-2");
    expect(placed.flow.nodes.filter((node) => node.id === "hang-up")).toEqual([flow().nodes[2]]);
    expect(placed.flow.edges).toEqual([...flow().edges, { from: "hours", port: "holiday", to: "hang-up-2" }]);
  });

  it("is added with no cable when none is given, as a palette click adds it", () => {
    const placed = placeBlock(flow(), { type: "hang_up" }, { x: 160, y: 160 });
    expect(placed.flow.nodes.map((node) => node.id)).toEqual(["inbound", "hours", "hang-up", "hang-up-2"]);
    expect(placed.flow.edges).toEqual(flow().edges);
  });

  it("is added with no cable when the port the cable came from is gone", () => {
    const fromGoneBlock = placeBlock(flow(), { type: "hang_up" }, { x: 0, y: 0 }, { node: "menu", port: "next" });
    expect(fromGoneBlock.flow.edges).toEqual(flow().edges);
    const fromGonePort = placeBlock(flow(), { type: "hang_up" }, { x: 0, y: 0 }, { node: "hours", port: "next" });
    expect(fromGonePort.flow.edges).toEqual(flow().edges);
    expect(fromGonePort.flow.nodes).toHaveLength(4);
  });
});

describe("a cable let go of", () => {
  const outside = { nodeId: "hours", id: "outside", type: "source" as const };

  it("over empty canvas, from an output port, names that port", () => {
    expect(looseCable({ fromHandle: outside, toNode: null }, true)).toEqual({ node: "hours", port: "outside" });
  });

  it("from an input jack names nothing", () => {
    expect(looseCable({ fromHandle: { nodeId: "hours", id: null, type: "target" }, toNode: null }, true)).toBeNull();
  });

  it("at a jack or over a block names nothing", () => {
    expect(looseCable({ fromHandle: outside, toNode: { id: "hang-up" } }, true)).toBeNull();
    expect(looseCable({ fromHandle: outside, toNode: null }, false)).toBeNull();
  });

  it("with no cable in progress names nothing", () => {
    expect(looseCable({ fromHandle: null, toNode: null }, true)).toBeNull();
  });
});
