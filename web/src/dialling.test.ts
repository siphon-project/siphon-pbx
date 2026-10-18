import { describe, expect, it } from "vitest";
import type { NumberPlan } from "./api/types";
import {
  formatNumberList,
  NO_PLAN,
  parseNumberList,
  planChanged,
  planForm,
  planIsComplete,
  typeList,
} from "./dialling";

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

  it("starts each list's text from the stored plan", () => {
    expect(planForm(plan).typed).toEqual({ emergency_numbers: "112", premium_prefixes: "90" });
    expect(planForm({ ...plan, emergency_numbers: ["112", "911"] }).typed.emergency_numbers).toBe("112, 911");
    expect(planForm(NO_PLAN)).toEqual({ plan: NO_PLAN, typed: { emergency_numbers: "", premium_prefixes: "" } });
  });

  it("keeps a list exactly as it is typed, separators and all, while reading the numbers out of it", () => {
    let form = planForm(NO_PLAN);
    // One keystroke at a time, as the field hands them over: a comma or a space just typed has no
    // number after it yet, and must still be there for the next digit to land after it.
    for (const text of ["1", "11", "112", "112,", "112, ", "112, 9", "112, 91", "112, 911"]) {
      form = typeList(form, "emergency_numbers", text);
      expect(form.typed.emergency_numbers).toBe(text);
    }
    expect(form.plan.emergency_numbers).toEqual(["112", "911"]);
    form = typeList(form, "premium_prefixes", "90 ");
    expect(form.typed.premium_prefixes).toBe("90 ");
    expect(form.plan.premium_prefixes).toEqual(["90"]);
    // Typing in one list leaves the other, and the rest of the plan, as they were.
    expect(form.typed.emergency_numbers).toBe("112, 911");
    expect(form.plan.emergency_numbers).toEqual(["112", "911"]);
    expect(form.plan.country_code).toBe("");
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
