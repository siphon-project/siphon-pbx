import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { Console } from "./Console";

vi.mock("../router", async (original) => ({
  ...await original<typeof import("../router")>(),
  useLocation: () => ({ path: "/organisations", query: new URLSearchParams() }),
}));

describe("the console account menu", () => {
  it("renders exactly once in the page Topbar and never in the sidebar", () => {
    const markup = renderToStaticMarkup(createElement(Console, {
      operator: { operator_id: "op-1", name: "Robin Hale", email: "robin@example.com" },
      locale: null,
      onLocale: vi.fn(),
      release: "test",
      onSignedOut: vi.fn(),
    }));
    const header = markup.match(/<header class="topbar">.*?<\/header>/s)?.[0];
    const sidebar = markup.match(/<aside class="sidebar">.*?<\/aside>/s)?.[0];
    expect(header).toContain('class="account-menu"');
    expect(header).toContain("Robin Hale");
    expect(header).toContain("Add organisation");
    expect(markup.match(/class="account-menu"/g)).toHaveLength(1);
    expect(sidebar).toBeDefined();
    expect(sidebar).not.toContain("Robin Hale");
    expect(sidebar).not.toContain("account-menu");
    expect(markup).not.toContain('class="signed-in"');
  });
});
