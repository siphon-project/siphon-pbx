// The allowed web origins card, as the organisation's settings and the operator's page render it.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import originsFixture from "../api/websocket-origins.fixture.json";
import { describeOrigins, sameOrigins, WebOriginsCard } from "./WebOriginsCard";

function card(view: { origins: string[] } | null): string {
  return renderToStaticMarkup(createElement(WebOriginsCard, { view, onSave: async (written) => written }));
}

describe("the allowed web origins card", () => {
  it("says an empty list enforces nothing and lists no rows", () => {
    const html = card(originsFixture.empty);
    expect(html).toContain("An empty list enforces nothing.");
    expect(html).toContain("any website may open");
    expect(html).not.toContain("<table");
  });

  it("lists each origin with a remove button, and says what a list does", () => {
    const html = card(originsFixture.listed);
    expect(html).toContain("https://shop.example.com");
    expect(html).toContain("https://app.example.net:8443");
    expect(html).toContain('aria-label="Remove https://shop.example.com"');
    expect(html).toContain("any other website gets a 403");
  });

  it("offers nothing to save until the list changes, and waits while loading", () => {
    expect(card(originsFixture.listed)).toMatch(/<button[^>]*disabled[^>]*>Saved<\/button>/);
    const loading = card(null);
    expect(loading).toContain("Loading");
    expect(loading).not.toContain("Add origin");
  });
  it("disables adding until something is typed, and leaves what an origin is to the server", () => {
    expect(card(originsFixture.empty)).toMatch(/<button[^>]*disabled[^>]*type="submit"|<button[^>]*type="submit"[^>]*disabled/);
  });
});

describe("describeOrigins and sameOrigins", () => {
  it("says an empty list enforces nothing, and a list refuses every other website", () => {
    expect(describeOrigins(originsFixture.empty.origins)).toMatch(/any website may open/);
    expect(describeOrigins(originsFixture.listed.origins)).toMatch(/any other website gets a 403/);
  });

  it("compares lists without regard to order", () => {
    const [first, second] = ["https://app.example.net:8443", "https://shop.example.com"];
    expect(sameOrigins([first, second], [second, first])).toBe(true);
    expect(sameOrigins([first], [])).toBe(false);
  });
});
