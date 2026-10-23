import { describe, expect, it } from "vitest";
import { describeRules, ordered, warningFor, wouldRefuseYou } from "./access";
import { ApiError } from "./api/client";
import fixture from "./api/access.fixture.json";
import type { AccessRule } from "./api/types";

// Written by the API's own test from what it answered (crates/siphon-pbx-api/tests/api.rs), so a field renamed
// on one side fails here rather than leaving the Access card reading nothing.
const rules = fixture.rules as AccessRule[];
const refused = fixture.refused as { status: number; error: { code: string; message: string } };

describe("an organisation's access rules", () => {
  it("reads the rules the server answered, deny first", () => {
    expect(rules.map((rule) => [rule.action, rule.network])).toEqual([
      ["deny", "192.0.2.66/32"],
      ["allow", "192.0.2.0/24"],
      ["allow", "2001:db8::/32"],
    ]);
    expect(ordered([...rules].reverse())).toEqual(rules);
  });

  it("says what a list means", () => {
    expect(describeRules([])).toBe("No rules: every address may use this organisation.");
    expect(describeRules(rules)).toBe(
      "Only the 2 networks allowed below may use this organisation, except the network denied.",
    );
    const denyOnly = rules.filter((rule) => rule.action === "deny");
    expect(describeRules(denyOnly)).toBe("Every address may use this organisation, except the network denied.");
  });

  it("warns that the first allow rule refuses everyone else, and only then", () => {
    const denyOnly = rules.filter((rule) => rule.action === "deny");
    expect(warningFor(denyOnly, "allow")).toMatch(/every address it does not name is refused/);
    // A call is refused by the same list, so the warning says whose calls stop with it.
    expect(warningFor(denyOnly, "allow")).toMatch(/your carrier's calls/);
    expect(warningFor(denyOnly, "allow")).toMatch(/Microsoft Teams/);
    expect(warningFor([], "allow")).not.toBeNull();
    // The controls: a second allow rule, or a deny rule, changes nobody else's access.
    expect(warningFor(rules, "allow")).toBeNull();
    expect(warningFor([], "deny")).toBeNull();
  });

  it("tells the server's refusal of a change that would shut you out from any other failure", () => {
    expect(refused.status).toBe(409);
    expect(wouldRefuseYou(new ApiError(refused.status, refused.error.code, refused.error.message, refused))).toBe(true);
    expect(wouldRefuseYou(new ApiError(409, "conflict", "a duplicate", null))).toBe(false);
    expect(wouldRefuseYou(new Error("network"))).toBe(false);
  });
});
