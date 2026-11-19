import { describe, expect, it } from "vitest";
import type { Issue } from "../api/types";
import type { Directory } from "../directory";
import type { Flow, FlowNode } from "../flow/model";
import { BLOCK_WIDTH, type CanvasState, canvasEdges, canvasNodes, rememberSizes, type Size } from "./canvas";
import { nodeSummary } from "./summary";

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

const hoursNode: FlowNode = {
  id: "hours",
  position: { x: 248, y: 40 },
  label: "Office hours",
  block: { type: "time_schedule", schedule: "office" },
};

function flow(): Flow {
  return {
    name: "Main line",
    nodes: [
      { id: "inbound", position: { x: 40, y: 40 }, block: { type: "inbound", numbers: ["+15550100"], ranges: [], catch_all: false } },
      hoursNode,
      { id: "bye", position: { x: 456, y: 40 }, block: { type: "hang_up" } },
    ],
    edges: [
      { from: "inbound", port: "next", to: "hours" },
      { from: "hours", port: "inside", to: "bye" },
      { from: "hours", port: "holiday", to: "bye" },
    ],
  };
}

function state(overrides: Partial<CanvasState> = {}): CanvasState {
  return {
    directory,
    issues: new Map(),
    selected: null,
    path: { steps: new Map(), ports: new Map() },
    sizes: new Map(),
    ...overrides,
  };
}

function moved(document: Flow, id: string, position: { x: number; y: number }): Flow {
  return { ...document, nodes: document.nodes.map((node) => (node.id === id ? { ...node, position } : node)) };
}

describe("blocks on the canvas", () => {
  it("keeps the measured size of a block whose position changed, so it is not hidden to be measured again", () => {
    const sizes = new Map<string, Size>([["hours", { width: 156, height: 118 }]]);
    const before = canvasNodes(flow(), state({ sizes }));
    const after = canvasNodes(moved(flow(), "hours", { x: 300, y: 72 }), state({ sizes }));
    const hours = after.find((node) => node.id === "hours");
    expect(hours?.position).toEqual({ x: 300, y: 72 });
    expect(hours?.measured).toEqual({ width: 156, height: 118 });
    // A drag builds a new node object at every step; the size has to travel with each one.
    expect(hours).not.toBe(before.find((node) => node.id === "hours"));
  });

  it("gives a block that was never measured no size, so React Flow measures it", () => {
    const sizes = new Map<string, Size>([["hours", { width: 156, height: 118 }]]);
    const nodes = canvasNodes(flow(), state({ sizes }));
    expect(nodes.find((node) => node.id === "bye")?.measured).toBeUndefined();
    expect(nodes.find((node) => node.id === "inbound")?.measured).toBeUndefined();
  });

  it("draws every block at the card's own width, for the minimap", () => {
    const nodes = canvasNodes(flow(), state());
    expect(nodes.map((node) => node.width)).toEqual([BLOCK_WIDTH, BLOCK_WIDTH, BLOCK_WIDTH]);
    expect(nodes.map((node) => node.type)).toEqual(["block", "block", "block"]);
  });

  it("marks only the selected block as selected", () => {
    const nodes = canvasNodes(flow(), state({ selected: "hours" }));
    expect(nodes.map((node) => [node.id, node.selected])).toEqual([
      ["inbound", false],
      ["hours", true],
      ["bye", false],
    ]);
  });

  it("carries each block's summary, issues and wired ports", () => {
    const issue: Issue = { severity: "error", code: "unknown_schedule", node: "hours", message: "No schedule called office" };
    const nodes = canvasNodes(flow(), state({ issues: new Map([["hours", [issue]]]) }));
    const hours = nodes.find((node) => node.id === "hours");
    expect(hours?.data.node).toBe(hoursNode);
    expect(hours?.data.summary).toEqual(nodeSummary(hoursNode, directory));
    expect(hours?.data.summary.title).toBe("Office hours");
    expect(hours?.data.issues).toEqual([issue]);
    expect(hours?.data.connected).toEqual(["inside", "holiday"]);
    expect(nodes.find((node) => node.id === "bye")?.data.connected).toEqual([]);
    expect(nodes.find((node) => node.id === "bye")?.data.issues).toEqual([]);
  });

  it("carries the simulated call's path: the step a block came in and the ports it left through", () => {
    const path = { steps: new Map([["inbound", 1], ["hours", 2]]), ports: new Map([["hours", ["holiday"]]]) };
    const nodes = canvasNodes(flow(), state({ path }));
    expect(nodes.map((node) => node.data.step)).toEqual([1, 2, undefined]);
    expect(nodes.map((node) => node.data.takenPorts)).toEqual([[], ["holiday"], []]);
  });
});

describe("cables on the canvas", () => {
  it("draws one cable per edge, named by the port it leaves from", () => {
    const edges = canvasEdges(flow(), { selected: null, taken: new Set() });
    expect(edges.map((edge) => [edge.id, edge.source, edge.sourceHandle, edge.target])).toEqual([
      ["inbound:next", "inbound", "next", "hours"],
      ["hours:inside", "hours", "inside", "bye"],
      ["hours:holiday", "hours", "holiday", "bye"],
    ]);
  });

  it("marks only the selected cable as selected, so Delete removes that cable and no other", () => {
    const edges = canvasEdges(flow(), { selected: "hours:inside", taken: new Set() });
    expect(edges.map((edge) => [edge.id, edge.selected])).toEqual([
      ["inbound:next", false],
      ["hours:inside", true],
      ["hours:holiday", false],
    ]);
    expect(canvasEdges(flow(), { selected: null, taken: new Set() }).some((edge) => edge.selected)).toBe(false);
  });

  it("marks the cables the simulated call went along", () => {
    const edges = canvasEdges(flow(), { selected: null, taken: new Set(["inbound:next"]) });
    expect(edges.map((edge) => edge.className)).toEqual(["cable taken", "cable", "cable"]);
  });
});

describe("measured sizes", () => {
  it("keeps the size React Flow measured for each block", () => {
    const sizes = new Map<string, Size>();
    rememberSizes(sizes, [
      { id: "hours", type: "dimensions", dimensions: { width: 156, height: 118 } },
      { id: "bye", type: "dimensions", dimensions: { width: 156, height: 52 } },
    ]);
    rememberSizes(sizes, [{ id: "hours", type: "dimensions", dimensions: { width: 156, height: 140 } }]);
    expect([...sizes]).toEqual([
      ["hours", { width: 156, height: 140 }],
      ["bye", { width: 156, height: 52 }],
    ]);
  });

  it("forgets a block once it is removed", () => {
    const sizes = new Map<string, Size>([
      ["hours", { width: 156, height: 118 }],
      ["bye", { width: 156, height: 52 }],
    ]);
    rememberSizes(sizes, [{ id: "hours", type: "remove" }]);
    expect([...sizes.keys()]).toEqual(["bye"]);
  });

  it("ignores changes that carry no size", () => {
    const sizes = new Map<string, Size>([["hours", { width: 156, height: 118 }]]);
    rememberSizes(sizes, [
      { id: "hours", type: "dimensions" },
      { id: "hours", type: "position", position: { x: 1, y: 2 } },
      { id: "hours", type: "select", selected: true },
    ]);
    expect([...sizes]).toEqual([["hours", { width: 156, height: 118 }]]);
  });
});
