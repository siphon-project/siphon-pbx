// A carve-out has to render as unavailable rather than fail when it is pressed. The API refuses either way
// (proven there); what this proves is that the page does not offer the operator a button whose only outcome
// is a 403, and that the organisation's own user still gets it.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { setViewing } from "../view";
import { Tokens } from "./Tokens";

afterEach(() => {
  vi.unstubAllGlobals();
  setViewing(null);
});

/** The page's first render, with no tokens read yet. The page shows its own MCP endpoint, so it needs an
 *  address to build one from. */
function markup(): string {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response("[]", { status: 200 })),
  );
  vi.stubGlobal("window", { location: { origin: "https://office.example.com" } });
  return renderToStaticMarkup(createElement(Tokens));
}

/** The one `<button>` whose text is `label`. */
function button(page: string, label: string): string {
  const found = page.match(new RegExp(`<button[^>]*>(?:(?!</button>).)*${label}`, "s"));
  expect(found, `no ${label} button on the page`).not.toBeNull();
  return found?.[0] ?? "";
}

describe("issuing an API token", () => {
  it("is offered to the organisation's own user", () => {
    expect(button(markup(), "New token")).not.toContain("disabled");
  });

  it("is unavailable, and says why, for an operator acting as the organisation", () => {
    setViewing({ operator: "Robin Hale", expires_at: "2026-09-29T12:30:00Z" });
    const offered = button(markup(), "New token");
    expect(offered).toContain("disabled");
    expect(offered).toContain("would still work afterwards");
  });
});
