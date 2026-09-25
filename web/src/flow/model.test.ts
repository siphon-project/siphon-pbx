import { describe, expect, it } from "vitest";
import fixture from "./ports.fixture.json";
import {
  type Block,
  type Flow,
  type FlowNode,
  isOwnMailbox,
  newNodeId,
  portId,
  portLabel,
  ports,
  RINGING_EXTENSION,
  variablesIn,
} from "./model";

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

describe("a voicemail block's mailbox", () => {
  const targets = (fixture as { block: Block }[])
    .filter((entry) => entry.block.type === "voicemail")
    .map((entry) => (entry.block.type === "voicemail" ? entry.block.mailbox : null));

  it("comes both ways in the shared fixture", () => {
    expect(targets).toContainEqual("general");
    expect(targets).toContainEqual(RINGING_EXTENSION);
  });

  it("tells a mailbox named here from somebody's own", () => {
    expect(isOwnMailbox("general")).toBe(false);
    expect(isOwnMailbox(RINGING_EXTENSION)).toBe(true);
    expect(isOwnMailbox({ of: "ringing_extension" })).toBe(true);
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

describe("variables in a flow", () => {
  const setting = (id: string, name: string): FlowNode => ({
    id,
    position: { x: 0, y: 0 },
    block: { type: "set_variable", name, value: { from: "static", value: "nl" } },
  });

  it("lists each name a set variable block sets once, sorted, leaving out blocks without a name", () => {
    const flow: Flow = {
      name: "Main line",
      nodes: [
        setting("language", "language"),
        setting("tier", "customer_tier"),
        setting("language-again", "language"),
        setting("unnamed", ""),
        setting("blank", "  "),
        { id: "match", position: { x: 0, y: 0 }, block: { type: "match_variable", name: "department", cases: [] } },
        { id: "bye", position: { x: 0, y: 0 }, block: { type: "hang_up" } },
      ],
      edges: [],
    };
    expect(variablesIn(flow)).toEqual(["customer_tier", "language"]);
  });

  it("is empty for a flow that sets none", () => {
    const flow: Flow = {
      name: "Main line",
      nodes: [{ id: "bye", position: { x: 0, y: 0 }, block: { type: "hang_up" } }],
      edges: [],
    };
    expect(variablesIn(flow)).toEqual([]);
  });
});
