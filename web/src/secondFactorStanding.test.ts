import { describe, expect, it } from "vitest";
import { ApiError } from "./api/client";
import type { SecondFactorRequirement, SecondFactorStanding } from "./api/types";
import { day } from "./format";
import { daysLeft, enrolmentReason, factorRefusal, factorSummary, graceNotice, mustEnrol, policyRefusal, policyView } from "./secondFactorStanding";

const requirement = (standing: SecondFactorStanding, deadline: string | null = null): SecondFactorRequirement => ({
  required: standing !== "not_required",
  standing,
  deadline,
});
const refusal = (status: number, code: string, message = "refused") => new ApiError(status, code, message, null);

describe("which sessions may only enrol", () => {
  it("is the enrolment-only standing and no other", () => {
    expect(mustEnrol(requirement("enrolment_only"))).toBe(true);
    for (const standing of ["not_required", "compliant", "exempt", "grace"] as const) {
      expect(mustEnrol(requirement(standing)), standing).toBe(false);
    }
  });

  it("is not the case for a session that reports no requirement, such as an operator's view of an organisation", () => {
    expect(mustEnrol(undefined)).toBe(false);
    expect(mustEnrol(null)).toBe(false);
  });

  it("says why, in the words of whoever is signed in", () => {
    expect(enrolmentReason("operator")).toContain("operator");
    expect(enrolmentReason("organisation")).toContain("organisation");
  });
});

describe("the grace notice", () => {
  const now = Date.parse("2030-01-10T12:00:00Z");

  it("names the deadline and the days left while there is grace", () => {
    const text = graceNotice(requirement("grace", "2030-01-15T12:00:00Z"), now);
    expect(text).toContain(day("2030-01-15T12:00:00Z"));
    expect(text).toContain("5 days");
  });

  it("says today on the last day and counts a part of a day as a day", () => {
    expect(graceNotice(requirement("grace", "2030-01-10T18:00:00Z"), now)).toContain("1 day away");
    expect(graceNotice(requirement("grace", "2030-01-10T11:00:00Z"), now)).toContain("today");
  });

  it("is never shown in any other standing, or without a deadline", () => {
    for (const standing of ["not_required", "compliant", "exempt", "enrolment_only"] as const) {
      expect(graceNotice(requirement(standing, "2030-01-15T12:00:00Z"), now), standing).toBeNull();
    }
    expect(graceNotice(requirement("grace", null), now)).toBeNull();
    expect(graceNotice(undefined, now)).toBeNull();
  });

  it("counts whole days up and floors at zero", () => {
    expect(daysLeft("2030-01-12T12:00:01Z", now)).toBe(3);
    expect(daysLeft("2029-12-01T00:00:00Z", now)).toBe(0);
    expect(daysLeft("soon", now)).toBeNull();
  });
});

describe("the refusal to remove the last second factor", () => {
  it("is said plainly with what to do instead", () => {
    const text = factorRefusal(refusal(409, "second_factor_required", "a second factor is required of this account"));
    expect(text).toBe("A second factor is required of this account. Add the other kind of second factor first, then remove this one.");
  });

  it("is not the answer to any other failure", () => {
    expect(factorRefusal(refusal(403, "forbidden"))).toBeNull();
    expect(factorRefusal(refusal(409, "conflict"))).toBeNull();
    expect(factorRefusal(new Error("offline"))).toBeNull();
  });
});

describe("a person's second factor in the users list", () => {
  it("says what they have, and none when they have nothing", () => {
    expect(factorSummary({ second_factor: false, passkeys: 0 })).toEqual({ label: "None", tone: "idle" });
    expect(factorSummary({ second_factor: true, passkeys: 0 })).toEqual({ label: "Authenticator app", tone: "ok" });
    expect(factorSummary({ second_factor: false, passkeys: 1 })).toEqual({ label: "1 passkey", tone: "ok" });
    expect(factorSummary({ second_factor: true, passkeys: 3 })).toEqual({ label: "Authenticator app, 3 passkeys", tone: "ok" });
  });
});

describe("the organisation's policy card", () => {
  it("lets an organisation turn it on and off by itself", () => {
    const off = policyView({ required: false, required_by_deployment: false, grace_days: 14 });
    expect(off).toMatchObject({ on: false, locked: false });
    const on = policyView({ required: true, required_by_deployment: false, grace_days: 14 });
    expect(on).toMatchObject({ on: true, locked: false });
    expect(on.graceNote).toContain("14 days");
  });

  it("locks the switch on, and says the deployment is why, when the deployment requires it", () => {
    const locked = policyView({ required: true, required_by_deployment: true, grace_days: 7 });
    expect(locked.locked).toBe(true);
    expect(locked.on).toBe(true);
    expect(locked.note).toContain("This PBX requires");
  });

  it("words no grace and one day of grace", () => {
    expect(policyView({ required: true, required_by_deployment: false, grace_days: 0 }).graceNote).toContain("no grace");
    expect(policyView({ required: true, required_by_deployment: false, grace_days: 1 }).graceNote).toContain("1 day ");
  });

  it("offers to set up your own factor first when the server says so", () => {
    expect(policyRefusal(refusal(409, "enrol_first"))).toMatchObject({ enrolFirst: true });
    expect(policyRefusal(refusal(409, "second_factor_required"))).toMatchObject({ enrolFirst: false });
  });

  it("leaves any other failure to the generic error", () => {
    expect(policyRefusal(refusal(500, "internal"))).toBeNull();
    expect(policyRefusal(refusal(409, "conflict"))).toBeNull();
    expect(policyRefusal("offline")).toBeNull();
  });
});
