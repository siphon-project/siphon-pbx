import { describe, expect, it } from "vitest";
import type { FlowSummary } from "./api/types";
import { LARGEST_BLOCK_LISTED, numberChoices, ownNumbers } from "./ownNumbers";

function flow(numbers: string[], ranges: { from: string; to: string }[] = []): FlowSummary {
  return {
    id: "f",
    name: "Main line",
    revision: 1,
    live_version: 1,
    latest_version: 1,
    numbers,
    ranges,
    catch_all: false,
    draft_changed: false,
    updated_at: "2026-11-18T10:00:00Z",
    direction: "inbound",
    default_outbound: false,
  };
}

describe("the organisation's own numbers", () => {
  it("lists named numbers as written and each number of a small block with a plus", () => {
    const listed = ownNumbers([flow(["+15550123"], [{ from: "15550140", to: "15550142" }])]);
    expect(listed).toEqual(["+15550123", "+15550140", "+15550141", "+15550142"]);
  });

  it("lists a number once when a block holds one that is also named", () => {
    const listed = ownNumbers([flow(["15550141"], [{ from: "15550140", to: "15550142" }])]);
    expect(listed.filter((number) => number.endsWith("5550141"))).toEqual(["15550141"]);
    expect(listed).toHaveLength(3);
  });

  it("leaves out a block too big to pick from, and keeps the named numbers beside it", () => {
    const last = 15550000000 + LARGEST_BLOCK_LISTED;
    const listed = ownNumbers([flow(["+15550123"], [{ from: "15550000000", to: String(last) }])]);
    expect(listed).toEqual(["+15550123"]);
    // The control: a block of exactly the largest size is listed.
    const exact = ownNumbers([flow([], [{ from: "15550000001", to: String(15550000000 + LARGEST_BLOCK_LISTED) }])]);
    expect(exact).toHaveLength(LARGEST_BLOCK_LISTED);
  });

  it("has nothing for an organisation whose flows claim none", () => {
    expect(ownNumbers([flow([])])).toEqual([]);
  });
});

describe("the choices of a number picker", () => {
  const own = ["+15550123", "+15550124"];

  it("offers only the organisation's numbers when the stored one is among them, under either spelling", () => {
    expect(numberChoices(own, "+15550123").map((choice) => choice.unlisted)).toEqual([false, false]);
    expect(numberChoices(own, "15550123")).toHaveLength(2);
    expect(numberChoices(own, null)).toHaveLength(2);
  });

  it("keeps a stored number that is not the organisation's, first and marked, so an old flow still renders", () => {
    const choices = numberChoices(own, "+15550199");
    expect(choices[0]).toEqual({
      value: "+15550199",
      label: "+15550199 (not one of the organisation's numbers)",
      unlisted: true,
    });
    expect(choices.slice(1).every((choice) => !choice.unlisted)).toBe(true);
  });
});
