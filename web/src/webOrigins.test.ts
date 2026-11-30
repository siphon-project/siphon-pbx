import { describe, expect, it } from "vitest";
import originsFixture from "./api/websocket-origins.fixture.json";
import type { WebsocketOrigins } from "./api/types";
import { addProblem, describeOrigins, MAX_ORIGINS, parseOrigin, sameOrigins, withOrigin } from "./webOrigins";

// The shape the API answered GET /organisation/websocket-origins with: the stored form, sorted.
const stored = originsFixture.listed as WebsocketOrigins;

function origin(text: string): string {
  const parsed = parseOrigin(text);
  if (!("origin" in parsed)) throw new Error(`expected an origin, got ${parsed.problem}`);
  return parsed.origin;
}

function problem(text: string): string {
  const parsed = parseOrigin(text);
  if (!("problem" in parsed)) throw new Error(`expected a problem, got ${parsed.origin}`);
  return parsed.problem;
}

describe("parseOrigin", () => {
  it("accepts what the server stores, unchanged", () => {
    for (const entry of stored.origins) expect(origin(entry)).toBe(entry);
  });

  it("writes the origin as the server does: lower case, the scheme's default port left out", () => {
    expect(origin("  https://Shop.Example.COM:443 ")).toBe("https://shop.example.com");
    expect(origin("https://app.example.net:8443")).toBe("https://app.example.net:8443");
    expect(origin("http://localhost:80")).toBe("http://localhost");
  });

  it("takes http for localhost and loopback addresses only", () => {
    expect(origin("http://localhost:3000")).toBe("http://localhost:3000");
    expect(origin("http://127.0.0.1:5173")).toBe("http://127.0.0.1:5173");
    expect(origin("http://[::1]:3000")).toBe("http://[::1]:3000");
    expect(problem("http://shop.example.com")).toContain("write https://shop.example.com");
    // The positive control beside it: the same host over https is accepted.
    expect(origin("https://shop.example.com")).toBe("https://shop.example.com");
  });

  it("refuses a path, a query, a fragment, credentials, a wildcard and null, in the server's words", () => {
    expect(problem("https://shop.example.com/")).toContain("no path, query or trailing slash");
    expect(problem("https://shop.example.com?x=1")).toContain("no path, query or trailing slash");
    expect(problem("https://shop.example.com#top")).toContain("no path, query or trailing slash");
    expect(problem("https://user@shop.example.com")).toContain("carries credentials");
    expect(problem("https://*.example.com")).toContain("wildcards are not allowed");
    expect(problem("null")).toContain("null is not an origin");
    expect(problem("shop.example.com")).toContain("must start with https://");
  });

  it("refuses a bad host and a bad port", () => {
    expect(problem("https://-bad-.example.com")).toContain("not a hostname");
    expect(problem("https://shop.example.1")).toContain("not a hostname");
    expect(problem("https://")).toContain("not a hostname");
    expect(problem("https://shop.example.com:0")).toContain("out of range");
    expect(problem("https://shop.example.com:70000")).toContain("out of range");
    expect(problem("https://shop.example.com:80a")).toContain("not a number");
    expect(problem("https://shop.example.com:")).toContain("not a number");
  });
});

describe("addProblem and withOrigin", () => {
  it("refuses an origin already listed, compared in stored form, and one past the cap", () => {
    expect(addProblem("https://SHOP.example.com:443", stored.origins)).toContain("listed already");
    expect(addProblem("https://other.example.com", stored.origins)).toBeNull();
    const full = Array.from({ length: MAX_ORIGINS }, (_, index) => `https://site${index}.example.com`);
    expect(addProblem("https://more.example.com", full)).toContain(`at most ${MAX_ORIGINS}`);
  });

  it("adds the stored form of what was typed", () => {
    expect(withOrigin(stored.origins, " https://Other.example.com:443 ")).toEqual([
      ...stored.origins,
      "https://other.example.com",
    ]);
  });
});

describe("describeOrigins and sameOrigins", () => {
  it("says an empty list enforces nothing, and a list refuses every other website", () => {
    expect(describeOrigins(originsFixture.empty.origins)).toMatch(/any website may open/);
    expect(describeOrigins(stored.origins)).toMatch(/any other website gets a 403/);
  });

  it("compares lists without regard to order", () => {
    expect(sameOrigins(["https://a.example.com", "https://b.example.com"], ["https://b.example.com", "https://a.example.com"])).toBe(true);
    expect(sameOrigins(["https://a.example.com"], [])).toBe(false);
  });
});
