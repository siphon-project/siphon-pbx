import { describe, expect, it } from "vitest";
import type { OrganisationNumber, Trunk } from "./api/types";
import { blankNumberForm, describeNumber, numberEntry, numberProblem, numbersOf, presentable, unassigned } from "./numbers";

const entry = (from: string, to: string, trunk: string | null): OrganisationNumber => ({
  id: `${from}-${to}`,
  from,
  to,
  label: null,
  trunk,
  created_at: "2026-11-19T10:00:00Z",
});
const trunk = (id: string) => ({ id, name: id }) as Trunk;

describe("a number as it is typed", () => {
  it("accepts one number and one block, and says what is wrong with the rest", () => {
    expect(numberProblem({ ...blankNumberForm(), from: "+15550100" })).toBeNull();
    expect(numberProblem({ ...blankNumberForm(), from: "+15550140", to: "+15550149" })).toBeNull();
    expect(numberProblem({ ...blankNumberForm(), from: "201" })).toMatch(/7 to 15 digits/);
    expect(numberProblem({ ...blankNumberForm(), from: "05550100" })).toMatch(/not starting with 0/);
    expect(numberProblem({ ...blankNumberForm(), from: "+15550140", to: "+1555014" })).toMatch(/same number of digits/);
    expect(numberProblem({ ...blankNumberForm(), from: "+15550149", to: "+15550140" })).toMatch(/higher/);
  });

  it("sends a single number with no end, and an empty label or trunk as none", () => {
    expect(numberEntry({ from: " +15550100 ", to: "", label: " ", trunk: "" })).toEqual({
      from: "+15550100",
      to: null,
      label: null,
      trunk: null,
    });
    expect(numberEntry({ from: "+15550140", to: "+15550149", label: "Sales", trunk: "t1" })).toEqual({
      from: "+15550140",
      to: "+15550149",
      label: "Sales",
      trunk: "t1",
    });
  });
});

describe("the entries of the list", () => {
  const entries = [entry("+15550100", "+15550100", "t1"), entry("+15550140", "+15550142", "t2"), entry("+15550200", "+15550200", null)];

  it("reads a single number as itself and a block with its size", () => {
    expect(describeNumber(entries[0] as OrganisationNumber)).toBe("+15550100");
    expect(describeNumber(entries[1] as OrganisationNumber)).toBe("+15550140 to +15550142 (3 numbers)");
  });

  it("separates a trunk's own numbers from another's and from the unassigned", () => {
    expect(numbersOf(entries, "t1").map((each) => each.from)).toEqual(["+15550100"]);
    expect(unassigned(entries).map((each) => each.from)).toEqual(["+15550200"]);
  });

  it("offers a trunk to present only its own numbers", () => {
    expect(presentable(entries, trunk("t1"))).toEqual(["+15550100"]);
    expect(presentable(entries, trunk("t2"))).toEqual(["+15550140", "+15550141", "+15550142"]);
    expect(presentable(entries, trunk("t3"))).toEqual([]);
  });
});
