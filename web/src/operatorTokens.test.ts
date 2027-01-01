import { describe, expect, it } from "vitest";
import served from "./api/operator-token.fixture.json";
import type { IssuedOperatorToken } from "./api/types";
import { OPERATOR_SCOPES, scopeLabels, tokenState } from "./operatorTokens";

// The JSON the server answered when a token was issued at the console, pinned by the API test that writes
// this file (its ids, times and token replaced by fixed ones).
const issued = served as IssuedOperatorToken;

describe("operator tokens", () => {
  it("reads a token as the server answers one just issued", () => {
    expect(issued.token.startsWith("spbx_op_")).toBe(true);
    expect(issued.token.endsWith(issued.hint)).toBe(true);
    expect(issued.created_by).toBe("Robin Hale");
    expect(scopeLabels(issued.scopes)).toBe("read organisations, create and set up organisations");
  });

  it("offers every scope the server takes and nothing else", () => {
    expect(OPERATOR_SCOPES.map((entry) => entry.scope)).toEqual([
      "organisations:read",
      "organisations:write",
      "voice-bot:write",
      "organisations:bots",
      "trunks:read",
      "trunks:write",
      "trunks:secrets",
      "extensions:read",
      "extensions:write",
      "extensions:credentials",
      "numbers:read",
      "numbers:write",
      "flows:write",
      "calls:web",
      "calls:originate",
      "cdrs:read",
      "prompts:read",
      "prompts:write",
      "queues:read",
      "queues:agents",
      "calls:history",
    ]);
    for (const scope of issued.scopes) {
      expect(OPERATOR_SCOPES.some((entry) => entry.scope === scope)).toBe(true);
    }
  });

  it("says a revoked token is revoked even before its expiry, and an expired one expired", () => {
    const before = Date.parse(issued.expires_at) - 1000;
    expect(tokenState(issued, before)).toBe("works");
    expect(tokenState(issued, Date.parse(issued.expires_at))).toBe("expired");
    expect(tokenState({ ...issued, revoked_at: "2026-10-02T09:00:00Z" }, before)).toBe("revoked");
  });
});
