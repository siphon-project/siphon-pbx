import { describe, expect, it } from "vitest";
import { describeMethods } from "./SignInCard";

describe("what the operator reads of an organisation's ways in", () => {
  it("says the provider-only setting refuses passwords, and the others do not", () => {
    expect(describeMethods({ password: false, passkey: false, oidc: true })).toContain("only");
    expect(describeMethods({ password: true, passkey: true, oidc: true })).not.toContain("refused");
    expect(describeMethods({ password: true, passkey: true, oidc: false })).toBe("Passwords and passkeys.");
  });
});
