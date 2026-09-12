import { describe, expect, it } from "vitest";
import fixture from "./ports.fixture.json";
import { type Block, type Flow, newNodeId, portId, portLabel, ports } from "./model";

describe("port rules", () => {
  it("match the Rust model for every block in the shared fixture", () => {
    for (const entry of fixture as { block: Block; ports: string[] }[]) {
      expect(ports(entry.block), JSON.stringify(entry.block)).toEqual(entry.ports);
    }
  });

  it("name menu options by key and port", () => {
    const menu = (fixture as { block: Block }[]).find((entry) => entry.block.type === "ivr_menu");
    expect(menu).toBeDefined();
    if (menu) {
      expect(portLabel(menu.block, "sales")).toBe("1 · sales");
      expect(portLabel(menu.block, "no_input")).toBe("no input");
    }
  });
});

describe("names", () => {
  it("turn typed names into port ids", () => {
    expect(portId("  Sales team! ")).toBe("sales_team");
    expect(portId("Key 1")).toBe("key_1");
  });

  it("give new nodes readable ids that are not taken", () => {
    const flow: Flow = {
      name: "Main line",
      nodes: [
        { id: "ivr-menu", position: { x: 0, y: 0 }, block: { type: "hang_up" } },
        { id: "ivr-menu-2", position: { x: 0, y: 0 }, block: { type: "hang_up" } },
      ],
      edges: [],
    };
    expect(newNodeId(flow, "ivr_menu")).toBe("ivr-menu-3");
    expect(newNodeId(flow, "hang_up")).toBe("hang-up");
  });
});
