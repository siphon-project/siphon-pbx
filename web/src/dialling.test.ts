import { describe, expect, it } from "vitest";
import fixture from "./api/dialling-plans.fixture.json";
import type { CountryPlan, NumberPlan } from "./api/types";
import {
  ANOTHER_COUNTRY,
  countryForZone,
  countryOfPlan,
  createPlan,
  editPlan,
  formatNumberList,
  NO_PLAN,
  pickCountry,
  pickZone,
  parseNumberList,
  planChanged,
  planForm,
  planIsComplete,
  typeList,
  warnsOfMissingPlan,
} from "./dialling";

const plan: NumberPlan = {
  country_code: "99",
  national_prefix: "0",
  international_prefix: "00",
  emergency_numbers: ["112"],
  premium_prefixes: ["90"],
  extension_digits: 6,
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
    expect(planChanged({ ...plan, extension_digits: 3 }, plan)).toBe(true);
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

// The table as the server emits it: `GET /operator/dialling-plans`, pinned by the API's own test.
const countries = fixture as CountryPlan[];
const netherlands = countries.find((country) => country.code === "NL")!;
const unitedStates = countries.find((country) => country.code === "US")!;

describe("the built-in countries", () => {
  it("suggests the country a time zone is in, and none for a zone no country in the table has", () => {
    expect(countryForZone(countries, "Europe/Amsterdam")?.code).toBe("NL");
    expect(countryForZone(countries, "America/Chicago")?.code).toBe("US");
    expect(countryForZone(countries, "America/Toronto")?.code).toBe("CA");
    expect(countryForZone(countries, "UTC")).toBeNull();
    expect(countryForZone(countries, "Asia/Kolkata")).toBeNull();
  });

  it("names the country a stored plan is exactly, and none once it has been changed", () => {
    expect(countryOfPlan(countries, netherlands.plan)?.code).toBe("NL");
    expect(countryOfPlan(countries, { ...netherlands.plan, premium_prefixes: ["90"] })).toBeNull();
    // The United States and Canada share one plan: either is a right answer, and one is given.
    expect(["US", "CA"]).toContain(countryOfPlan(countries, unitedStates.plan)?.code);
  });
});

describe("the plan a new organisation is created with", () => {
  it("starts from the country of the time zone it opens on, and is complete at once", () => {
    const start = createPlan(countries, "Europe/Amsterdam");
    expect(start.country).toBe("NL");
    expect(start.form.plan).toEqual(netherlands.plan);
    expect(planIsComplete(start.form.plan)).toBe(true);
    expect(start.chosen).toBe(false);
  });

  it("follows the time zone until the operator chooses a country", () => {
    let state = createPlan(countries, "Europe/Amsterdam");
    state = pickZone(state, countries, "America/New_York");
    expect(state.country).toBe("US");
    expect(state.form.plan.international_prefix).toBe("011");
    // A zone no country in the table has suggests nothing, and leaves the form empty rather than wrong.
    state = pickZone(state, countries, "UTC");
    expect(state.country).toBe("");
    expect(planIsComplete(state.form.plan)).toBe(false);

    // Chosen by the operator: the zone no longer moves it.
    state = pickCountry(state, countries, "NL");
    expect(state.chosen).toBe(true);
    expect(state.form.plan).toEqual(netherlands.plan);
    state = pickZone(state, countries, "America/New_York");
    expect(state.country).toBe("NL");
    expect(state.form.plan).toEqual(netherlands.plan);
  });

  it("keeps what the operator typed: an edit is a choice the zone does not undo", () => {
    let state = createPlan(countries, "Europe/Amsterdam");
    state = editPlan(state, typeList(state.form, "premium_prefixes", "90"));
    expect(state.chosen).toBe(true);
    expect(state.form.plan.premium_prefixes).toEqual(["90"]);
    state = pickZone(state, countries, "America/New_York");
    expect(state.form.plan.country_code).toBe("31");
    expect(state.form.typed.premium_prefixes).toBe("90");
  });

  it("lets a country outside the table be typed by hand, starting from what was there", () => {
    let state = createPlan(countries, "Europe/Amsterdam");
    state = pickCountry(state, countries, ANOTHER_COUNTRY);
    expect(state.country).toBe(ANOTHER_COUNTRY);
    expect(state.chosen).toBe(true);
    expect(state.form.plan).toEqual(netherlands.plan);
    // And a country picked from the table again fills the whole plan from it.
    state = pickCountry(state, countries, "US");
    expect(state.form.plan).toEqual(unitedStates.plan);
    expect(state.form.typed.emergency_numbers).toBe("911");
  });

  it("has no plan to offer before a country is chosen or suggested", () => {
    const state = createPlan(countries, "UTC");
    expect(state.country).toBe("");
    expect(state.form.plan).toEqual(NO_PLAN);
    expect(planIsComplete(state.form.plan)).toBe(false);
  });
});

describe("the warning an organisation with no dialling plan sees", () => {
  it("is shown to an administrator on every page but the one that fixes it", () => {
    expect(warnsOfMissingPlan("admin", "/flows", null)).toBe(true);
    expect(warnsOfMissingPlan("admin", "/extensions/201", null)).toBe(true);
    // The control: the same administrator, the same page, once there is a plan, sees nothing.
    expect(warnsOfMissingPlan("admin", "/flows", netherlands.plan)).toBe(false);
    // Not before the plan has been read, so it does not flash up for an organisation that has one.
    expect(warnsOfMissingPlan("admin", "/flows", undefined)).toBe(false);
    // The settings page says so itself, beside the fields.
    expect(warnsOfMissingPlan("admin", "/settings", null)).toBe(false);
    // A member can do nothing about it.
    expect(warnsOfMissingPlan("member", "/calls", null)).toBe(false);
  });
});
