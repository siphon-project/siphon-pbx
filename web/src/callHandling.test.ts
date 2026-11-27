import { describe, expect, it } from "vitest";
import { callHandlingLabels, formProblem, forwardingFromForm, targetKind } from "./callHandling";

const none = { always: null, busy: null, no_answer: null, no_answer_seconds: 20 };

describe("a typed forward target", () => {
  it("is an extension, a number outside with its +, or neither", () => {
    expect(targetKind("204")).toBe("extension");
    expect(targetKind(" 204 ")).toBe("extension");
    expect(targetKind("+15550188")).toBe("number");
    expect(targetKind("")).toBe("empty");
    // The controls: what the server refuses is refused here too, so the form says so before it is sent.
    for (const bad of ["2", "0204", "1234567", "15550188", "+0555018", "+1555", "sip:204@example.com", "*30"]) {
      expect(targetKind(bad)).toBe("invalid");
    }
  });
});

describe("the forwarding form", () => {
  it("sends empty targets as none and the time as typed or the standard one", () => {
    expect(forwardingFromForm({ always: "", busy: " 204 ", noAnswer: "+15550188", noAnswerSeconds: null })).toEqual({
      always: null,
      busy: "204",
      no_answer: "+15550188",
      no_answer_seconds: 20,
    });
  });

  it("is refused for an unreadable target or a time out of range, and not otherwise", () => {
    const fine = { always: "204", busy: "", noAnswer: "+15550188", noAnswerSeconds: 30 };
    expect(formProblem(fine)).toBeNull();
    expect(formProblem({ ...fine, busy: "0204" })).toMatch(/extension number/);
    expect(formProblem({ ...fine, noAnswerSeconds: 4 })).toMatch(/5 to 180/);
    expect(formProblem({ ...fine, noAnswerSeconds: 181 })).toMatch(/5 to 180/);
    expect(formProblem({ ...fine, noAnswerSeconds: 5 })).toBeNull();
    expect(formProblem({ ...fine, noAnswerSeconds: 120 })).toBeNull();
    expect(formProblem({ ...fine, noAnswerSeconds: 180 })).toBeNull();
  });
});

describe("what the extension list says about how an extension takes calls", () => {
  it("names do-not-disturb and forwards, and nothing for an extension that just rings", () => {
    expect(callHandlingLabels({ do_not_disturb: false, forwarding: none })).toEqual([]);
    const both = callHandlingLabels({
      do_not_disturb: true,
      forwarding: { ...none, busy: "204" },
    });
    expect(both.map((label) => label.text)).toEqual(["do not disturb", "forwards"]);
    expect(both[1]?.title).toContain("when busy to 204");
  });
});
