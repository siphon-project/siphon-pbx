import { describe, expect, it } from "vitest";
import { registrationOff } from "./extensionRegistration";

describe("an extension whose registration is switched off", () => {
  it("is labelled, and one that may register is not", () => {
    const off = registrationOff({ registration_allowed: false });
    expect(off?.text).toBe("registration off");
    expect(off?.title).toContain("not rung");
    // The control: the same call for an extension that registers says nothing.
    expect(registrationOff({ registration_allowed: true })).toBeNull();
  });
});
