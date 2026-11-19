import { describe, expect, it } from "vitest";
import { LINK_START_URL, linkOffer, linkReturn, nameProblem, personLabel } from "./identityLink";

describe("telling two people of the same name apart", () => {
  it("puts the address beside the name, so duplicates differ", () => {
    const first = personLabel({ name: "Sam Carter", email: "sam@example.com" });
    const second = personLabel({ name: "Sam Carter", email: "sam@corp.example" });
    expect(first).toBe("Sam Carter (sam@example.com)");
    expect(first).not.toBe(second);
  });
});

describe("renaming", () => {
  it("accepts a name and refuses an empty one or one over 80 characters", () => {
    expect(nameProblem("  Sam Carter ")).toBeNull();
    expect(nameProblem("x".repeat(80))).toBeNull();
    expect(nameProblem("   ")).not.toBeNull();
    expect(nameProblem("x".repeat(81))).not.toBeNull();
  });
});

describe("what the You page offers for the identity provider", () => {
  it("offers a link to somebody unlinked where the provider is offered, and nothing where it is not", () => {
    expect(linkOffer({ linked: false, offered: true, can_unlink: false })).toEqual({ canLink: true, canUnlink: false, unlinkBlocked: false });
    expect(linkOffer({ linked: false, offered: false, can_unlink: false }).canLink).toBe(false);
  });

  it("lets a linked person unlink when they keep a way in, and says why not when they do not", () => {
    expect(linkOffer({ linked: true, offered: true, can_unlink: true })).toEqual({ canLink: false, canUnlink: true, unlinkBlocked: false });
    expect(linkOffer({ linked: true, offered: true, can_unlink: false })).toEqual({ canLink: false, canUnlink: false, unlinkBlocked: true });
  });

  it("starts a link by navigating to the public route", () => {
    expect(LINK_START_URL).toBe("/api/v1/session/identity-provider/link/start");
  });
});

describe("what the provider's answer leaves in the address", () => {
  it("reads the state to finish and drops it from the address", () => {
    expect(linkReturn("?link=abc_DEF-1")).toEqual({ state: "abc_DEF-1", error: null, rest: "" });
  });

  it("reads a refusal's code, and nothing when there was no answer", () => {
    expect(linkReturn("?link_error=oidc_denied")).toEqual({ state: null, error: "oidc_denied", rest: "" });
    expect(linkReturn("")).toEqual({ state: null, error: null, rest: "" });
  });

  it("keeps whatever else the address carried", () => {
    expect(linkReturn("?x=1&link=s").rest).toBe("?x=1");
  });
});
