import { describe, expect, it } from "vitest";
import type { Block, Flow } from "../flow/model";
import { pickResource, resourceKind } from "./drawer";

function flow(): Flow {
  return {
    name: "Main line",
    nodes: [
      { id: "hours", position: { x: 248, y: 40 }, block: { type: "time_schedule", schedule: "office" } },
      { id: "welcome", position: { x: 456, y: 40 }, block: { type: "announcement", prompt: "" } },
      {
        id: "menu",
        position: { x: 664, y: 40 },
        block: {
          type: "ivr_menu",
          prompt: "greeting",
          attempts: 3,
          response_timeout_ms: 5000,
          digit_timeout_ms: 3000,
          invalid_prompt: null,
          options: [{ port: "option_1", digits: "1" }],
        },
      },
      { id: "sales", position: { x: 872, y: 40 }, block: { type: "queue", queue: "", breakout_key: "0" } },
    ],
    edges: [
      { from: "hours", port: "inside", to: "welcome" },
      { from: "welcome", port: "next", to: "menu" },
    ],
  };
}

function blockOf(document: Flow, id: string): Block | undefined {
  return document.nodes.find((node) => node.id === id)?.block;
}

describe("what the drawer made is picked in", () => {
  it("names a new schedule in the time schedule block it was made from", () => {
    const picked = pickResource(flow(), "hours", "schedule", "late-shift");
    expect(blockOf(picked, "hours")).toEqual({ type: "time_schedule", schedule: "late-shift" });
  });

  it("names a new queue in the queue block and keeps its breakout key", () => {
    const picked = pickResource(flow(), "sales", "queue", "support");
    expect(blockOf(picked, "sales")).toEqual({ type: "queue", queue: "support", breakout_key: "0" });
  });

  it("names a new prompt as an announcement's prompt", () => {
    const picked = pickResource(flow(), "welcome", "prompt", "hello");
    expect(blockOf(picked, "welcome")).toEqual({ type: "announcement", prompt: "hello" });
  });

  it("names a new prompt as a menu's prompt or its wrong key prompt, whichever it was made for", () => {
    expect(blockOf(pickResource(flow(), "menu", "prompt", "new-menu"), "menu")).toMatchObject({
      prompt: "new-menu",
      invalid_prompt: null,
    });
    expect(blockOf(pickResource(flow(), "menu", "invalid_prompt", "try-again"), "menu")).toMatchObject({
      prompt: "greeting",
      invalid_prompt: "try-again",
    });
  });

  it("builds on the flow as it is when the save finishes, so a block moved meanwhile stays where it went", () => {
    const moved: Flow = {
      ...flow(),
      nodes: flow().nodes.map((node) => (node.id === "hours" ? { ...node, position: { x: 300, y: 120 } } : node)),
    };
    const picked = pickResource(moved, "hours", "schedule", "late-shift");
    expect(picked.nodes.find((node) => node.id === "hours")?.position).toEqual({ x: 300, y: 120 });
    expect(picked.edges).toBe(moved.edges);
  });

  it("leaves every other block as it was", () => {
    const before = flow();
    const picked = pickResource(before, "welcome", "prompt", "hello");
    for (const node of picked.nodes) {
      if (node.id !== "welcome") expect(node).toBe(before.nodes.find((other) => other.id === node.id));
    }
  });

  it("leaves the flow as it is when the block was deleted while the drawer was open", () => {
    const before = flow();
    expect(pickResource(before, "gone", "schedule", "late-shift")).toBe(before);
  });

  it("leaves the flow as it is for a field the block does not have", () => {
    const before = flow();
    expect(pickResource(before, "hours", "queue", "support")).toBe(before);
    expect(pickResource(before, "welcome", "invalid_prompt", "hello")).toBe(before);
  });

  it("leaves the flow as it is when the block already names it, so undo gets no empty step", () => {
    const before = flow();
    expect(pickResource(before, "hours", "schedule", "office")).toBe(before);
    expect(pickResource(before, "menu", "prompt", "greeting")).toBe(before);
  });
});

describe("the drawer a field opens", () => {
  it("is the prompt drawer for both of a menu's prompts", () => {
    expect(resourceKind("prompt")).toBe("prompt");
    expect(resourceKind("invalid_prompt")).toBe("prompt");
  });

  it("is the schedule or queue drawer for a schedule or a queue", () => {
    expect(resourceKind("schedule")).toBe("schedule");
    expect(resourceKind("queue")).toBe("queue");
  });
});
