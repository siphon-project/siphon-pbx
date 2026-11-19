import { describe, expect, it } from "vitest";
import { LARGEST_BLOCK_LISTED, numberChoices, ownNumbers, unownedBlocks, unownedClaims } from "./ownNumbers";

const entry = (from: string, to = from) => ({ from, to });

describe("the organisation's own numbers", () => {
  it("lists a single number and each number of a small block, with a plus", () => {
    const listed = ownNumbers([entry("+15550123"), entry("+15550140", "+15550142")]);
    expect(listed).toEqual(["+15550123", "+15550140", "+15550141", "+15550142"]);
  });

  it("lists a number once when two entries read as it", () => {
    const listed = ownNumbers([entry("+15550141"), entry("15550140", "15550142")]);
    expect(listed.filter((number) => number.endsWith("5550141"))).toEqual(["+15550141"]);
    expect(listed).toHaveLength(3);
  });

  it("leaves out a block too big to pick from, and keeps the single numbers beside it", () => {
    const last = 15550000000 + LARGEST_BLOCK_LISTED;
    const listed = ownNumbers([entry("+15550123"), entry("+15550000000", `+${last}`)]);
    expect(listed).toEqual(["+15550123"]);
    // The control: a block of exactly the largest size is listed.
    const exact = ownNumbers([entry("+15550000001", `+${15550000000 + LARGEST_BLOCK_LISTED}`)]);
    expect(exact).toHaveLength(LARGEST_BLOCK_LISTED);
  });

  it("has nothing for an organisation that owns none", () => {
    expect(ownNumbers([])).toEqual([]);
  });
});

describe("the claims an inbound block makes against the list", () => {
  const owned = [entry("+15550100"), entry("+15550140", "+15550149"), entry("+15550150", "+15550159")];

  it("flags a number outside the list and leaves a number inside it, under either spelling", () => {
    expect(unownedClaims(["+15550101", "15550100", "+15550145"], owned)).toEqual(["+15550101"]);
  });

  it("does not hold a number the list cannot hold to it, as the server does not", () => {
    expect(unownedClaims(["100", "0201234567"], owned)).toEqual([]);
  });

  it("counts adjoining entries as one when a block spans them, and flags one that leaves them", () => {
    expect(unownedBlocks([{ from: "+15550145", to: "+15550155" }], owned)).toEqual([]);
    expect(unownedBlocks([{ from: "+15550145", to: "+15550165" }], owned)).toEqual(["+15550145-+15550165"]);
  });

  it("flags every claim when the organisation owns nothing", () => {
    expect(unownedClaims(["+15550100"], [])).toEqual(["+15550100"]);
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
