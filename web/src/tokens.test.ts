import { describe, expect, it } from "vitest";
import { expired, LIFETIMES, mcpEndpoint, scopeSummary, TOKEN_SCOPES } from "./tokens";

describe("TOKEN_SCOPES", () => {
  it("offers each scope the server issues, once, and says what each lets a token do", () => {
    expect(TOKEN_SCOPES.map((each) => each.scope)).toEqual([
      "flows:read",
      "calls:originate",
      "recordings:read",
      "calls:web",
      "calls:translate",
      "cdrs:read",
      "prompts:read",
      "prompts:write",
      "transfers:read",
      "transfers:write",
      "queues:read",
      "calls:live",
      "queues:agents",
      "calls:events",
      "calls:history",
    ]);
    expect(TOKEN_SCOPES.map((each) => scopeSummary(each.scope))).toEqual([
      "reads flows",
      "places calls",
      "reads recordings",
      "asks for web-call tokens",
      "switches call translation",
      "pulls call detail records",
      "reads prompts",
      "uploads and deletes prompts",
      "reads transfer destinations",
      "sets transfer destinations",
      "reads queue status",
      "reads live calls",
      "logs queue agents in and out",
      "follows call events",
      "reads a call's history",
    ]);
  });
});

describe("expired", () => {
  const token = { expires_at: "2026-12-13T12:00:00Z" };
  const at = (iso: string) => Date.parse(iso);

  it("is false while the token still works", () => {
    expect(expired(token, at("2026-12-13T11:59:59Z"))).toBe(false);
  });

  it("is true from the moment it expires", () => {
    expect(expired(token, at("2026-12-13T12:00:00Z"))).toBe(true);
    expect(expired(token, at("2027-01-01T00:00:00Z"))).toBe(true);
  });
});

describe("mcpEndpoint", () => {
  it("is /mcp at the address the page is served from", () => {
    expect(mcpEndpoint("https://office.example.com")).toBe("https://office.example.com/mcp");
    expect(mcpEndpoint("http://office.localhost:5173")).toBe("http://office.localhost:5173/mcp");
  });

  it("does not double a trailing slash", () => {
    expect(mcpEndpoint("https://office.example.com/")).toBe("https://office.example.com/mcp");
  });
});

describe("LIFETIMES", () => {
  it("offers only lifetimes the server accepts, the default among them", () => {
    for (const days of LIFETIMES) {
      expect(days).toBeGreaterThanOrEqual(1);
      expect(days).toBeLessThanOrEqual(365);
    }
    expect(LIFETIMES).toContain(90);
  });
});
