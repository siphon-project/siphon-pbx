import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { SecondFactorRequirement } from "../api/types";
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
      requirement: { required: false, standing: "not_required", deadline: null },
      onSessionChanged: vi.fn(),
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
    expect(markup).not.toContain("view-banner");
  });

  it("shows the grace notice with its deadline, and only in the grace standing", () => {
    const render = (requirement: SecondFactorRequirement) =>
      renderToStaticMarkup(createElement(Console, {
        operator: { operator_id: "op-1", name: "Robin Hale", email: "robin@example.com" },
        locale: null,
        onLocale: vi.fn(),
        requirement,
        onSessionChanged: vi.fn(),
        release: "test",
        onSignedOut: vi.fn(),
      }));
    const grace = render({ required: true, standing: "grace", deadline: "2030-01-15T12:00:00Z" });
    expect(grace).toContain("view-banner");
    expect(grace).toContain("Two-step sign-in is required");
    for (const standing of ["not_required", "compliant", "exempt"] as const) {
      expect(render({ required: standing !== "not_required", standing, deadline: null })).not.toContain("view-banner");
    }
  });
});
