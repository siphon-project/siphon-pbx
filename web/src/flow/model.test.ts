import { describe, expect, it } from "vitest";
import { newBlock } from "./catalogue";
import fixture from "./ports.fixture.json";
import {
  type Block,
  type Flow,
  type FlowNode,
  freeDigits,
  freePortId,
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

describe("a voice block's bot", () => {
  const voice = (fixture as { block: Block }[])
    .map((entry) => entry.block)
    .filter((block) => block.type === "voice_bot" || block.type === "voice_menu");

  const named = voice.map((block) => (block.type === "voice_bot" || block.type === "voice_menu" ? block.bot : "?"));

  /**
   * The field is read here through `Block`, so taking `bot` off the model in model.ts stops this file
   * compiling — which is what `tsc --noEmit` is for. What the assertions add is the part a type cannot say:
   * the Rust model writes the field on every voice block, so a block naming none is distinguishable from
   * one written before a flow could say, and both spellings are in the fixture rather than only one.
   */
  it("comes both named and unnamed in the shared fixture, and is never simply absent", () => {
    expect(voice.length).toBeGreaterThan(1);
    expect(named).toContain(null);
    expect(named.some((bot) => typeof bot === "string" && bot !== "")).toBe(true);
    expect(named).not.toContain(undefined);
  });

  it("leaves the block's ports alone, whichever bot it names", () => {
    for (const block of voice) {
      const withoutABot: Block = { ...block, bot: null };
      expect(ports(withoutABot)).toEqual(ports(block));
    }
  });

  /**
   * The agreement a type cannot check, because the fixture is JSON: every field the Rust model writes on a
   * voice block is a field a block made here carries, and none is left over. A field added upstream and not
   * added to `newBlock` fails here, and so does `bot` dropped from `newBlock` — which is the way a block
   * would start out saying nothing at all rather than saying "no bot".
   */
  it("carries exactly the fields a voice block made here carries", () => {
    // `destinations` is the one optional field: absent is every one of the organisation's transfer
    // destinations, which is what a new block starts with, so a new block leaves it out rather than writing it.
    const required = (keys: string[]) => keys.filter((key) => key !== "destinations").sort();
    for (const block of voice) {
      expect(required(Object.keys(block)), block.type).toEqual(Object.keys(newBlock(block.type, {})).sort());
    }
    expect(voice.some((block) => "destinations" in block)).toBe(true);
    expect(Object.keys(newBlock("voice_bot", {}))).not.toContain("destinations");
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

  const matchOn = (casePorts: string[]): Block => ({
    type: "match_variable",
    name: "caller.number",
    cases: casePorts.map((port) => ({ port, matcher: { kind: "equals", value: "+15550100" } })),
  });

  const menuOf = (keys: string[]): Block => ({
    type: "ivr_menu",
    prompt: "menu",
    attempts: 3,
    response_timeout_ms: 5000,
    digit_timeout_ms: 3000,
    invalid_prompt: null,
    options: keys.map((digits, index) => ({ port: `option_${index + 1}`, digits })),
  });

  it("give a new case or option a port no other output of the block goes by", () => {
    expect(freePortId(matchOn([]), "case")).toBe("case_1");
    expect(freePortId(matchOn(["case_1", "case_2"]), "case")).toBe("case_3");
    // Counting the cases would say case_2 here, which the case that is left already goes by.
    expect(freePortId(matchOn(["case_2"]), "case")).toBe("case_1");
    expect(freePortId(matchOn(["case_1", "case_3"]), "case")).toBe("case_2");
    expect(freePortId(menuOf(["1", "2"]), "option")).toBe("option_3");
  });

  it("give a new option the first key the menu has free", () => {
    const options = (keys: string[]) => {
      const menu = menuOf(keys);
      return menu.type === "ivr_menu" ? menu.options : [];
    };
    expect(freeDigits(options([]))).toBe("1");
    expect(freeDigits(options(["1", "2"]))).toBe("3");
    // Counting the options would repeat the 2 the remaining option already answers to.
    expect(freeDigits(options(["2"]))).toBe("1");
    // 1 would be ambiguous with 12, which the validator refuses, so it is skipped too.
    expect(freeDigits(options(["12"]))).toBe("2");
    expect(freeDigits(options(["1", "2", "3", "4", "5", "6", "7", "8", "9"]))).toBe("0");
    expect(freeDigits(options(["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "*"]))).toBe("#");
    expect(freeDigits(options(["1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "*", "#"]))).toBe("");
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
