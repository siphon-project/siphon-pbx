import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import handedOver from "../api/handed-over-trace.fixture.json";
import type { FlowSummary, Simulation, TraceEntry } from "../api/types";
import type { Directory } from "../directory";
import { blockInfo, newBlock } from "../flow/catalogue";
import { type Block, type Flow, type FlowNode, ports } from "../flow/model";
import { directionOf, directionOfEdited, flowChoices, flowLabel, flowTarget } from "../goToFlow";
import { BlockForm } from "./BlockForm";
import { pathThrough } from "./simulationPath";
import { steps } from "./SimulationPanel";
import { blockParams, blockTitle } from "./summary";

const DEPARTMENT = "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f";
const OTHER_INBOUND = "5e7f2a1b-4c6d-4b8e-9fa0-1b2c3d4e5f60";
const DRAFT_ONLY = "6f8a3b2c-5d7e-4c9f-a0b1-2c3d4e5f6071";
const GOING_OUT = "7a9b4c3d-6e8f-4da0-b1c2-3d4e5f607182";
const THIS_FLOW = "8b0c5d4e-7f90-4eb1-82d3-4e5f60718293";

function summary(id: string, name: string, direction: FlowSummary["direction"], live: number | null): FlowSummary {
  return {
    id,
    name,
    revision: 1,
    live_version: live,
    latest_version: live,
    numbers: [],
    ranges: [],
    catch_all: false,
    draft_changed: false,
    updated_at: "2026-09-16T16:05:00Z",
    direction,
    default_outbound: false,
  };
}

const flows: FlowSummary[] = [
  summary(THIS_FLOW, "Main line", "inbound", 2),
  summary(DEPARTMENT, "Sales", "inbound", 3),
  summary(OTHER_INBOUND, "Support", "inbound", 1),
  summary(DRAFT_ONLY, "Night desk", "inbound", null),
  summary(GOING_OUT, "Out to carrier", "outbound", 1),
];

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
  providedAnnouncementEndpoint: [],
  providedVoiceBot: [],
  transferDestinations: [],
  flows,
};

const goTo = (flow: string): Extract<Block, { type: "go_to_flow" }> => ({ type: "go_to_flow", flow });

function inspector(block: Block, open?: (flow: string) => void): string {
  const node: FlowNode = { id: "hand_over", position: { x: 0, y: 0 }, block };
  const flow: Flow = { name: "Main line", nodes: [node, { id: "in", position: { x: 0, y: 0 }, block: { type: "inbound", numbers: [], ranges: [], catch_all: false } }], edges: [] };
  return renderToStaticMarkup(
    createElement(BlockForm, { node, flow, flowId: THIS_FLOW, directory, onChange: () => {}, onPick: () => {}, onOpenFlow: open }),
  );
}

describe("the go to flow block", () => {
  it("sits in the routing family and is added naming no flow", () => {
    expect(blockInfo("go_to_flow").family).toBe("route");
    expect(newBlock("go_to_flow", {})).toEqual(goTo(""));
  });

  it("has one output, for the flow not being there", () => {
    expect(ports(goTo(DEPARTMENT))).toEqual(["unavailable"]);
  });

  it("is titled by the flow it names, or says it names none", () => {
    expect(blockTitle(goTo(DEPARTMENT), directory)).toBe("Sales");
    expect(blockTitle(goTo(""), directory)).toBe("no flow");
    expect(blockTitle(goTo("00000000-0000-4000-8000-000000000000"), directory)).toBe("a flow that is gone");
    expect(blockParams(goTo(DEPARTMENT), directory)).toEqual([]);
  });

});

describe("which flows the picker offers", () => {
  it("offers the other flows that go the same way, and not the flow itself or one going the other way", () => {
    expect(flowChoices(flows, "inbound", THIS_FLOW).map((choice) => choice.name)).toEqual(["Sales", "Support", "Night desk"]);
    expect(flowChoices(flows, "outbound", THIS_FLOW).map((choice) => choice.name)).toEqual(["Out to carrier"]);
  });

  it("marks a flow with no live version, and only that one", () => {
    const live = Object.fromEntries(flowChoices(flows, "inbound", THIS_FLOW).map((choice) => [choice.name, choice.live]));
    expect(live).toEqual({ Sales: true, Support: true, "Night desk": false });
  });

  it("reads the way a flow goes off its entry block", () => {
    const entry = (block: Block): Flow => ({ name: "f", nodes: [{ id: "a", position: { x: 0, y: 0 }, block }], edges: [] });
    expect(directionOf(entry({ type: "outbound" } as Block))).toBe("outbound");
    expect(directionOf(entry({ type: "hang_up" } as Block))).toBe("inbound");
  });

  it("does not turn an inbound flow round for an outbound block left on its canvas", () => {
    const node = (id: string, block: Block) => ({ id, position: { x: 0, y: 0 }, block });
    const stray = node("b", { type: "outbound" } as Block);
    const mixed: Flow = { name: "f", nodes: [node("a", { type: "inbound" } as Block), stray], edges: [] };
    expect(directionOf(mixed)).toBe("inbound");
    // The positive control: without the inbound block the same outbound block does decide it.
    expect(directionOf({ ...mixed, nodes: [stray] })).toBe("outbound");
  });

  it("takes the way the edited flow goes from the server's summary, and the draft only without one", () => {
    const outboundDraft: Flow = { name: "f", nodes: [{ id: "a", position: { x: 0, y: 0 }, block: { type: "outbound" } as Block }], edges: [] };
    // Listed inbound although the draft in hand has only an outbound block: the server's word stands.
    expect(directionOfEdited(flows, THIS_FLOW, outboundDraft)).toBe("inbound");
    expect(directionOfEdited([], THIS_FLOW, outboundDraft)).toBe("outbound");
    expect(directionOfEdited(flows, undefined, outboundDraft)).toBe("outbound");
  });

  it("tells a flow that is there from one that is gone and from none named", () => {
    expect(flowTarget(flows, "").state).toBe("none");
    expect(flowTarget(flows, DEPARTMENT).state).toBe("found");
    expect(flowTarget(flows, "00000000-0000-4000-8000-000000000000").state).toBe("missing");
    expect(flowLabel(flows, DRAFT_ONLY)).toBe("Night desk");
  });
});

describe("the go to flow inspector", () => {
  it("offers flows by name, storing the id and never showing it, without the flow itself or an outbound one", () => {
    const form = inspector(goTo(""));
    expect(form).toContain(`<option value="${DEPARTMENT}">Sales</option>`);
    expect(form).toContain(`<option value="${OTHER_INBOUND}">Support</option>`);
    expect(form).not.toContain(`>${DEPARTMENT}<`);
    expect(form).not.toContain(`value="${THIS_FLOW}"`);
    expect(form).not.toContain("Out to carrier");
    expect(form).toContain('<option value="" selected="">');
  });

  it("notes a flow that is not live, in the list and under the chosen one", () => {
    const form = inspector(goTo(DRAFT_ONLY));
    expect(form).toContain(`<option value="${DRAFT_ONLY}" selected="">Night desk (not live)</option>`);
    expect(form).toContain("Not live");
    expect(inspector(goTo(DEPARTMENT))).not.toContain("Not live");
  });

  it("keeps a flow the organisation no longer has chosen and says it is gone", () => {
    const gone = "00000000-0000-4000-8000-000000000000";
    const form = inspector(goTo(gone));
    expect(form).toContain(`<option value="${gone}" selected="">a flow this organisation no longer has</option>`);
    expect(form).not.toContain(`>${gone}<`);
    expect(form).not.toContain("Open ");
  });

  it("links to the flow it names only when it can leave by way of the editor", () => {
    expect(inspector(goTo(DEPARTMENT), () => {})).toContain(`href="/flows/${DEPARTMENT}"`);
    expect(inspector(goTo(DEPARTMENT), () => {})).toContain("Open Sales");
    expect(inspector(goTo(DEPARTMENT))).not.toContain(`href="/flows/${DEPARTMENT}"`);
    expect(inspector(goTo(""), () => {})).not.toContain("Open ");
  });
});

// The trace exactly as the server emitted it for a call that was handed over. Its `flow` is the flow the
// call was handed to, so the flow on the canvas is another one.
const trace = handedOver.trace as unknown as TraceEntry[];
const CANVAS_FLOW = "1a2b3c4d-0000-4000-8000-000000000001";

describe("the simulated call on the canvas of the flow it started in", () => {
  it("lights the blocks of this flow up to the hand-over and none of the other flow's, whose ids are the same", () => {
    const path = pathThrough(trace, CANVAS_FLOW);
    expect([...path.steps]).toEqual([
      ["in", 1],
      ["hand_over", 2],
    ]);
    expect(path.steps.has("department_prompt")).toBe(false);
    expect([...path.edges]).toEqual(["in:next"]);
    expect(path.ports.get("in")).toEqual(["next"]);
  });

  it("says where the call carried on, at the block that handed it over", () => {
    const path = pathThrough(trace, CANVAS_FLOW);
    expect([...path.handedOver]).toEqual([["hand_over", { flow: handedOver.flow, version: handedOver.version }]]);
  });

  it("lights the blocks of the flow the call was handed to when that is the flow on the canvas", () => {
    const path = pathThrough(trace, handedOver.flow);
    expect(path.steps.has("department_prompt")).toBe(true);
    expect(path.handedOver.size).toBe(0);
  });

  it("is plain for a call that was never handed over", () => {
    const plain = trace.slice(0, 2);
    const path = pathThrough(plain, CANVAS_FLOW);
    expect([...path.steps.keys()]).toEqual(["in"]);
    expect(path.handedOver.size).toBe(0);
  });

  it("puts the hand-over on the card of the block as the name of the flow", () => {
    const named = { ...directory, flows: [summary(handedOver.flow, "Sales", "inbound", 3)] };
    expect(flowLabel(named.flows, handedOver.flow)).toBe("Sales");
  });
});

describe("the steps listed under the simulator", () => {
  const simulation = { trace, duration_ms: 4500 } as unknown as Simulation;
  const title = (node: string) => ({ title: node, kind: "", family: "end", icon: "hangup" as const });

  it("stops at the block that handed the call over and says where it went", () => {
    const list = steps(simulation, title, { flow: CANVAS_FLOW, nameOf: () => "Sales" });
    expect(list.map((step) => step.node)).toEqual(["in", "hand_over"]);
    expect(list[1]?.detail).toBe("continued in Sales");
  });

  it("lists the whole trace when no flow is said to be on the canvas", () => {
    expect(steps(simulation, title).map((step) => step.node)).toContain("department_prompt");
  });
});
