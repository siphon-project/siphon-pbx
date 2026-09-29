// The banner is the whole of "a viewer can always tell they are inside someone else's organisation, and
// leave". A session inside an organisation renders that organisation's own app, so if this ever stopped
// saying whose it is, an operator could change the wrong organisation believing they were in the console.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ViewInfo } from "../api/types";
import { ViewBanner } from "./ViewBanner";

afterEach(() => {
  vi.useRealTimers();
});

function markup(viewing: ViewInfo, at: string): string {
  vi.useFakeTimers();
  vi.setSystemTime(new Date(at));
  return renderToStaticMarkup(
    createElement(ViewBanner, { viewing, organisation: "Example Office", onLeave: () => {} }),
  );
}

const viewing: ViewInfo = { operator: "Robin Hale", expires_at: "2026-09-29T12:30:00Z" };

describe("the banner an operator sees inside an organisation", () => {
  it("names whose organisation this is and who is in it", () => {
    const banner = markup(viewing, "2026-09-29T12:00:00Z");
    expect(banner).toContain("Example Office");
    expect(banner).toContain("Robin Hale");
    expect(banner).toContain("acting as");
  });

  it("says how long is left, because the session is time-boxed", () => {
    expect(markup(viewing, "2026-09-29T12:00:00Z")).toContain("30 min left");
    expect(markup(viewing, "2026-09-29T12:29:30Z")).toContain("ending now");
  });

  it("offers the way out on every page it is on", () => {
    const banner = markup(viewing, "2026-09-29T12:00:00Z");
    expect(banner).toContain("Leave");
    expect(banner).toMatch(/<button[^>]*type="button"[^>]*>\s*Leave\s*<\/button>/);
  });

  it("is announced rather than silent, so it is not only a colour", () => {
    expect(markup(viewing, "2026-09-29T12:00:00Z")).toContain('role="status"');
  });
});
