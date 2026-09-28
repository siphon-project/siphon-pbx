import { describe, expect, it } from "vitest";
import { CATALOGUE } from "../flow/catalogue";
import { blockGroups } from "./BlockList";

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
});
