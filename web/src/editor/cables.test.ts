import { describe, expect, it } from "vitest";
import { type Block, type Flow, type FlowNode, freeDigits, freePortId, ports } from "../flow/model";
import { looseCable, placeBlock, replaceBlock, wire } from "./cables";

function flow(): Flow {
  return {
    name: "Main line",
    nodes: [
      { id: "inbound", position: { x: 40, y: 40 }, block: { type: "inbound", numbers: ["+15550100"], ranges: [], catch_all: false } },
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

/** A match block on the caller's number, one case per port named. */
function matchOn(casePorts: string[]): Block {
  return {
    type: "match_variable",
    name: "caller.number",
    cases: casePorts.map((port, index) => ({
      port,
      matcher: { kind: "equals", value: `+1555010${index + 1}` },
    })),
  };
}

/** A menu with one option per port named, keyed 1, 2, ... */
function menuOf(optionPorts: string[]): Block {
  return {
    type: "ivr_menu",
    prompt: "menu",
    attempts: 3,
    response_timeout_ms: 5000,
    digit_timeout_ms: 3000,
    invalid_prompt: null,
    options: optionPorts.map((port, index) => ({ port, digits: String(index + 1) })),
  };
}

/** A flow whose `branch` block sends two callers their own way and everyone else to the goodbye. */
function branching(branch: Block, branchPorts: [string, string, ...string[]]): Flow {
  const [first, second, ...rest] = branchPorts;
  return {
    name: "Main line",
    nodes: [
      { id: "inbound", position: { x: 0, y: 0 }, block: { type: "inbound", numbers: ["+15550100"], ranges: [], catch_all: false } },
      { id: "branch", position: { x: 200, y: 0 }, block: branch },
      { id: "sales", position: { x: 400, y: 0 }, block: { type: "announcement", prompt: "sales" } },
      { id: "support", position: { x: 400, y: 120 }, block: { type: "announcement", prompt: "support" } },
      { id: "hang-up", position: { x: 600, y: 0 }, block: { type: "hang_up" } },
    ],
    edges: [
      { from: "inbound", port: "next", to: "branch" },
      { from: "branch", port: first, to: "sales" },
      { from: "branch", port: second, to: "support" },
      ...rest.map((port) => ({ from: "branch", port, to: "hang-up" })),
      { from: "sales", port: "next", to: "hang-up" },
      { from: "support", port: "next", to: "hang-up" },
    ],
  };
}

function blockOf(flow: Flow, id: string): Block {
  const node = flow.nodes.find((candidate) => candidate.id === id);
  if (!node) throw new Error(`no block ${id}`);
  return node.block;
}

/** The node as the inspector hands it back, with `block` on it. */
function edited(flow: Flow, id: string, block: Block): FlowNode {
  const node = flow.nodes.find((candidate) => candidate.id === id);
  if (!node) throw new Error(`no block ${id}`);
  return { ...node, block };
}

/** Which block each of a block's cables leads to, by the port it leaves from. */
function cablesFrom(flow: Flow, id: string): Record<string, string> {
  return Object.fromEntries(flow.edges.filter((edge) => edge.from === id).map((edge) => [edge.port, edge.to]));
}

describe("a match block whose cases change", () => {
  it("unplugs the cable of a case that is removed", () => {
    const before = branching(matchOn(["case_1", "case_2"]), ["case_1", "case_2", "no_match"]);
    const after = replaceBlock(before, edited(before, "branch", matchOn(["case_1"])));
    expect(cablesFrom(after, "branch")).toEqual({ case_1: "sales", no_match: "hang-up" });
  });

  // The reported bug: a case is deleted and another put in its place. The deleted case's cable used
  // to stay in the document, and the new case, numbered from how many cases were left, came up under
  // the same port name and inherited it: calls matching the new case went where the deleted one led.
  for (const [position, removed, kept] of [
    ["first", 0, { case_2: "support", no_match: "hang-up" }],
    ["second", 1, { case_1: "sales", no_match: "hang-up" }],
  ] as const) {
    it(`gives a case put in place of the ${position} one a port of its own, with no cable on it`, () => {
      const before = branching(matchOn(["case_1", "case_2"]), ["case_1", "case_2", "no_match"]);
      const shorter = matchOn(["case_1", "case_2"]);
      if (shorter.type !== "match_variable") throw new Error("not a match block");
      const without = replaceBlock(
        before,
        edited(before, "branch", { ...shorter, cases: shorter.cases.filter((_, index) => index !== removed) }),
      );
      expect(cablesFrom(without, "branch")).toEqual(kept);

      const left = blockOf(without, "branch");
      if (left.type !== "match_variable") throw new Error("not a match block");
      const port = freePortId(left, "case");
      const replaced = replaceBlock(
        without,
        edited(without, "branch", {
          ...left,
          cases: [...left.cases, { port, matcher: { kind: "equals", value: "" } }],
        }),
      );
      expect(ports(blockOf(replaced, "branch"))).toContain(port);
      expect(cablesFrom(replaced, "branch")).toEqual(kept);
      expect(cablesFrom(replaced, "branch")[port]).toBeUndefined();
    });
  }

  it("keeps a renamed case's cable, on the name it now goes by", () => {
    const before = branching(matchOn(["case_1", "case_2"]), ["case_1", "case_2", "no_match"]);
    const after = replaceBlock(before, edited(before, "branch", matchOn(["sales_team", "case_2"])));
    expect(cablesFrom(after, "branch")).toEqual({ sales_team: "sales", case_2: "support", no_match: "hang-up" });
  });

  it("leaves one cable on a case renamed onto the name of another", () => {
    const before = branching(matchOn(["case_1", "case_2"]), ["case_1", "case_2", "no_match"]);
    const after = replaceBlock(before, edited(before, "branch", matchOn(["case_2", "case_2"])));
    expect(after.edges.filter((edge) => edge.from === "branch" && edge.port === "case_2")).toHaveLength(1);
  });

  it("leaves the cables exactly as they were when changing a matcher, which no port depends on", () => {
    const before = branching(matchOn(["case_1", "case_2"]), ["case_1", "case_2", "no_match"]);
    const same = matchOn(["case_1", "case_2"]);
    if (same.type !== "match_variable") throw new Error("not a match block");
    const after = replaceBlock(
      before,
      edited(before, "branch", {
        ...same,
        cases: same.cases.map((entry, index) =>
          index === 0 ? { port: entry.port, matcher: { kind: "starts_with", prefix: "+32" } } : entry,
        ),
      }),
    );
    expect(after.edges).toBe(before.edges);
  });

  it("changes nothing when the block is no longer in the flow", () => {
    const before = branching(matchOn(["case_1", "case_2"]), ["case_1", "case_2", "no_match"]);
    const gone: FlowNode = { id: "match-variable", position: { x: 0, y: 0 }, block: matchOn([]) };
    expect(replaceBlock(before, gone)).toEqual(before);
  });
});

describe("a menu whose options change", () => {
  const menuPorts: [string, string, ...string[]] = ["option_1", "option_2", "no_input", "invalid"];

  it("unplugs a removed option's cable, and an option put in its place takes none", () => {
    const before = branching(menuOf(["option_1", "option_2"]), menuPorts);
    const shorter = menuOf(["option_1"]);
    const without = replaceBlock(before, edited(before, "branch", shorter));
    expect(cablesFrom(without, "branch")).toEqual({ option_1: "sales", no_input: "hang-up", invalid: "hang-up" });

    const left = blockOf(without, "branch");
    if (left.type !== "ivr_menu") throw new Error("not a menu");
    const port = freePortId(left, "option");
    const replaced = replaceBlock(
      without,
      edited(without, "branch", { ...left, options: [...left.options, { port, digits: freeDigits(left.options) }] }),
    );
    expect(cablesFrom(replaced, "branch")[port]).toBeUndefined();
    expect(cablesFrom(replaced, "branch")).toEqual({ option_1: "sales", no_input: "hang-up", invalid: "hang-up" });
  });

  it("keeps a renamed option's cable", () => {
    const before = branching(menuOf(["option_1", "option_2"]), menuPorts);
    const after = replaceBlock(before, edited(before, "branch", menuOf(["sales", "option_2"])));
    expect(cablesFrom(after, "branch")).toEqual({
      sales: "sales",
      option_2: "support",
      no_input: "hang-up",
      invalid: "hang-up",
    });
  });
});

describe("a block whose ports do not come from its settings", () => {
  it("keeps every cable when a ring group's members change", () => {
    const group: Block = { type: "ring_group", extensions: ["201", "202"], strategy: "all", timeout_secs: 20 };
    const before = branching(group, ["no_answer", "busy", "unavailable"]);
    const after = replaceBlock(
      before,
      edited(before, "branch", { type: "ring_group", extensions: ["203"], strategy: "sequential", timeout_secs: 15 }),
    );
    expect(cablesFrom(after, "branch")).toEqual(cablesFrom(before, "branch"));
  });

  it("unplugs a queue's breakout cable when its breakout key goes", () => {
    const queue: Block = { type: "queue", queue: "sales", breakout_key: "0" };
    const before = branching(queue, ["failover", "breakout"]);
    const after = replaceBlock(before, edited(before, "branch", { type: "queue", queue: "sales", breakout_key: null }));
    expect(cablesFrom(after, "branch")).toEqual({ failover: "sales" });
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
