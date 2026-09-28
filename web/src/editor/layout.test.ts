import { describe, expect, it } from "vitest";
import type { Flow } from "../flow/model";
import { COLUMN_WIDTH, ORIGIN, ROW_HEIGHT, tidy } from "./layout";

function flow(): Flow {
  return {
    name: "Main line",
    nodes: [
      { id: "inbound", position: { x: 900, y: 900 }, block: { type: "inbound", numbers: ["+15550100"], ranges: [], catch_all: false } },
      { id: "hours", position: { x: 0, y: 0 }, block: { type: "time_schedule", schedule: "office" } },
      { id: "menu", position: { x: 0, y: 0 }, block: { type: "announcement", prompt: "closed" } },
      { id: "bye", position: { x: 0, y: 0 }, block: { type: "hang_up" } },
      { id: "stray", position: { x: 5, y: 5 }, block: { type: "hang_up" } },
    ],
    edges: [
      { from: "inbound", port: "next", to: "hours" },
      { from: "hours", port: "inside", to: "menu" },
      { from: "hours", port: "outside", to: "bye" },
      { from: "menu", port: "next", to: "bye" },
    ],
  };
}

describe("tidy up", () => {
  it("puts each block one column further than what leads to it", () => {
    const placed = tidy(flow());
    const at = (id: string) => placed.nodes.find((node) => node.id === id)?.position;
    expect(at("inbound")).toEqual(ORIGIN);
    expect(at("hours")?.x).toBe(ORIGIN.x + COLUMN_WIDTH);
    expect(at("menu")?.x).toBe(ORIGIN.x + 2 * COLUMN_WIDTH);
    // `bye` is reached from the schedule's outside port, one column after it, and shares that
    // column with the announcement, so it sits a row lower.
    expect(at("bye")?.x).toBe(ORIGIN.x + 2 * COLUMN_WIDTH);
    expect(at("bye")?.y).toBe(ORIGIN.y + ROW_HEIGHT);
  });

  it("parks what nothing leads to in a column of its own", () => {
    const placed = tidy(flow());
    const stray = placed.nodes.find((node) => node.id === "stray")?.position;
    expect(stray?.x).toBe(ORIGIN.x + 3 * COLUMN_WIDTH);
  });

  it("keeps the blocks and cables themselves untouched", () => {
    const before = flow();
    const after = tidy(before);
    expect(after.edges).toEqual(before.edges);
    expect(after.nodes.map((node) => node.id)).toEqual(before.nodes.map((node) => node.id));
    expect(after.nodes.map((node) => node.block)).toEqual(before.nodes.map((node) => node.block));
  });
});
