import { describe, expect, it } from "vitest";
import { describeMethods } from "./SignInCard";

describe("what the operator reads of an organisation's ways in", () => {
  it("says the provider-only setting refuses passwords, and the others do not", () => {
    expect(describeMethods({ password: false, passkey: false, oidc: true })).toContain("only");
    expect(describeMethods({ password: true, passkey: true, oidc: true })).not.toContain("refused");
    expect(describeMethods({ password: true, passkey: true, oidc: false })).toBe("Passwords and passkeys.");
    // Combinations the three switches allow now, each named for what is on.
    expect(describeMethods({ password: false, passkey: true, oidc: true })).toBe("Its identity provider and passkeys.");
    expect(describeMethods({ password: true, passkey: false, oidc: false })).toBe("Passwords.");
  });
});
