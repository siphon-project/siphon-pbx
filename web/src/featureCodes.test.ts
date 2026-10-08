import { describe, expect, it } from "vitest";
import type { FeatureCode, Toggle } from "./api/types";
import { describeFeatureCode, isFeatureCode } from "./featureCodes";

/**
 * The same table the Rust test
 * `feature_codes::tests::a_code_starts_with_a_reserved_character_and_holds_only_what_a_keypad_sends`
 * asserts, deliberately word for word. The server is authoritative; this holds the browser's copy to
 * the same answers, so the two cannot disagree about which codes the form will offer to save.
 */
const CODES = ["*72", "#72", "*8", "##", "*123456789012345"];
const NOT_CODES = ["", "*", "#", "72", "+3155501", "*7a", "*72#x", "*1234567890123456", " *72"];

describe("a feature code's shape", () => {
  it("accepts a reserved prefix followed by what a keypad sends", () => {
    for (const code of CODES) expect(isFeatureCode(code), code).toBe(true);
  });

  it("refuses anything an extension or a number could also be", () => {
    for (const code of NOT_CODES) expect(isFeatureCode(code), code).toBe(false);
  });

  it("refuses every extension number, which is what keeps a code from shadowing one", () => {
    // The extension range is 2 to 6 digits (`extensions::NUMBER_DIGITS`). None of them may be a code,
    // or a dialled extension could be swallowed by a feature code before it ever rang.
    for (const number of ["20", "201", "4711", "999999"]) expect(isFeatureCode(number), number).toBe(false);
  });
});

function code(over: Partial<FeatureCode>): FeatureCode {
  return {
    code: "*72",
    name: "Night service on",
    action: { kind: "set_toggle", toggle: "t1", state: "on" },
    confirmation: null,
    created_at: "2026-10-04T10:00:00Z",
    ...over,
  };
}

/** The same code, set to one of the three states. */
function state(which: "on" | "off" | "flip"): FeatureCode {
  return code({ action: { kind: "set_toggle", toggle: "t1", state: which } });
}

const NIGHT: Toggle = {
  id: "t1",
  name: "Night service",
  on: false,
  changed_at: "2026-10-04T09:00:00Z",
  used_in: [],
};

describe("what a feature code does, in words", () => {
  it("names the override and which way it sets it", () => {
    expect(describeFeatureCode(state("on"), [NIGHT])).toBe("turns “Night service” on");
    expect(describeFeatureCode(state("off"), [NIGHT])).toBe("turns “Night service” off");
    expect(describeFeatureCode(state("flip"), [NIGHT])).toBe("flips “Night service”");
  });

  it("says so when the override has been deleted, rather than showing its id", () => {
    const orphan = code({ action: { kind: "set_toggle", toggle: "gone", state: "on" } });
    expect(describeFeatureCode(orphan, [NIGHT])).toBe("turns an override that no longer exists on");
  });

  /**
   * A pickup code names nobody, and the sentence has to say both of its forms: the same code dialled
   * bare and dialled with an extension after it are different calls, which nothing else in the console
   * would tell an operator.
   */
  it("says that a pickup code takes a ringing call, in both of the forms it is dialled", () => {
    const pickup = code({ code: "*8", name: "Pick up", action: { kind: "pick_up" } });
    const words = describeFeatureCode(pickup, [NIGHT]);
    expect(words).toContain("picks up a ringing call");
    expect(words).toContain("rung longest");
    expect(words).toContain("extension after it");
    // And it reads nothing about an override, which is the mistake a shared sentence would make.
    expect(words).not.toContain("Night service");
    expect(words).not.toContain("no longer exists");
  });
});
