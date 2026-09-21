import { describe, expect, it } from "vitest";
import type { NumberPlan } from "./api/types";
import { formatNumberList, NO_PLAN, parseNumberList, planChanged, planIsComplete } from "./dialling";

const plan: NumberPlan = {
  country_code: "99",
  national_prefix: "0",
  international_prefix: "00",
  emergency_numbers: ["112"],
  premium_prefixes: ["90"],
};

describe("the dialling plan form", () => {
  it("reads a list however it was typed or pasted", () => {
    expect(parseNumberList("112, 911")).toEqual(["112", "911"]);
    expect(parseNumberList("112 911")).toEqual(["112", "911"]);
    expect(parseNumberList("112\n911;112")).toEqual(["112", "911"]);
    expect(parseNumberList("  ")).toEqual([]);
  });

  it("drops what is not a digit, so a pasted number cannot become a prefix that matches nothing", () => {
    // Each entry is cleaned on its own; the separators still separate.
    expect(parseNumberList("+31, (090)")).toEqual(["31", "090"]);
    expect(parseNumberList("1-1-2")).toEqual(["112"]);
    expect(parseNumberList("abc")).toEqual([]);
  });

  it("writes a stored list back as one line", () => {
    expect(formatNumberList(["112", "911"])).toBe("112, 911");
    expect(formatNumberList([])).toBe("");
  });

  it("knows whether there is anything to save", () => {
    expect(planChanged(plan, plan)).toBe(false);
    expect(planChanged(NO_PLAN, null)).toBe(false);
    expect(planChanged(plan, null)).toBe(true);
    expect(planChanged({ ...plan, national_prefix: "8" }, plan)).toBe(true);
    expect(planChanged({ ...plan, emergency_numbers: ["112", "911"] }, plan)).toBe(true);
  });

  it("will not offer to save a plan that says nothing", () => {
    expect(planIsComplete(plan)).toBe(true);
    expect(planIsComplete(NO_PLAN)).toBe(false);
    expect(planIsComplete({ ...plan, country_code: " " })).toBe(false);
    expect(planIsComplete({ ...plan, international_prefix: "" })).toBe(false);
    // A country with no national prefix is a real country, not an incomplete form.
    expect(planIsComplete({ ...plan, national_prefix: "" })).toBe(true);
  });
});
