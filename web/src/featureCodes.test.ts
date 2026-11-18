import { describe, expect, it } from "vitest";
import type { FeatureCode, Toggle } from "./api/types";
import {
  canAnnounce,
  describeFeatureCode,
  isFeatureCode,
  SUGGESTED_CODES,
  unclaimedSuggestions,
} from "./featureCodes";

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

describe("the codes that change the dialling phone's own settings", () => {
  it("says whose settings they change, and that a forward takes the number dialled after it", () => {
    const dnd = code({ code: "*78", action: { kind: "set_do_not_disturb", state: "on" } });
    expect(describeFeatureCode(dnd, [NIGHT])).toBe("sets do not disturb on for the phone that dials it");
    const flip = code({ code: "*80", action: { kind: "set_do_not_disturb", state: "flip" } });
    expect(describeFeatureCode(flip, [NIGHT])).toBe("flips do not disturb for the phone that dials it");
    const forward = code({ code: "*90", action: { kind: "forward", when: "busy" } });
    expect(describeFeatureCode(forward, [NIGHT])).toBe(
      "forwards calls that find the phone busy of the phone that dials it to the number dialled after the code",
    );
    const cancel = code({ code: "*74", action: { kind: "cancel_forward", when: "all" } });
    expect(describeFeatureCode(cancel, [NIGHT])).toBe("cancels every forward of the phone that dials it");
    const cancelOne = code({ code: "*93", action: { kind: "cancel_forward", when: "no_answer" } });
    expect(describeFeatureCode(cancelOne, [NIGHT])).toBe(
      "cancels the forward of calls the phone does not answer of the phone that dials it",
    );
    // None of them reads about an override, which is the mistake a shared sentence would make.
    for (const action of [dnd, flip, forward, cancel, cancelOne]) {
      expect(describeFeatureCode(action, [NIGHT])).not.toContain("override");
    }
  });

  it("lets every kind announce except a pickup", () => {
    expect(canAnnounce({ kind: "pick_up" })).toBe(false);
    for (const action of [
      { kind: "set_toggle", toggle: "t1", state: "on" },
      { kind: "set_do_not_disturb", state: "off" },
      { kind: "forward", when: "always" },
      { kind: "cancel_forward", when: "all" },
    ] as const) {
      expect(canAnnounce(action), action.kind).toBe(true);
    }
  });

  it("suggests the conventional codes, all of them valid, and not one already claimed", () => {
    expect(SUGGESTED_CODES.map((suggestion) => suggestion.code)).toEqual([
      "*72", "*73", "*90", "*91", "*92", "*93", "*78", "*79",
    ]);
    for (const suggestion of SUGGESTED_CODES) expect(isFeatureCode(suggestion.code), suggestion.code).toBe(true);
    const claimed = code({ code: "*72", action: { kind: "forward", when: "always" } });
    const offered = unclaimedSuggestions([claimed]).map((suggestion) => suggestion.code);
    expect(offered).not.toContain("*72");
    // The control: the others are still offered, so the filter is by code and not a blanket refusal.
    expect(offered).toContain("*73");
    expect(offered).toHaveLength(SUGGESTED_CODES.length - 1);
  });
});
