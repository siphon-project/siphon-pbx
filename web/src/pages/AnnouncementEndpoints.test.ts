import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AnnouncementEndpoints } from "./AnnouncementEndpoints";
import { navFor, offers } from "../nav";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the announcement endpoints page", () => {
  /** The first render, before anything has been read: copy that does not wait on the server. */
  function markup(): string {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("[]", { status: 200 })),
    );
    return renderToStaticMarkup(createElement(AnnouncementEndpoints));
  }

  it("says nothing here is required and what the block does when the endpoint fails", () => {
    const page = markup();
    expect(page).toContain("Nothing here is required");
    expect(page).toContain("unavailable output");
  });

  it("says every request is signed, the secret is shown once, and the address must be https", () => {
    const page = markup();
    expect(page).toContain("X-Siphon-Signature");
    expect(page).toContain("shown once");
    expect(page).toContain("must be https");
    expect(page).not.toContain("bearer");
  });

  it("offers to add an endpoint from the moment it opens, and says it is still reading", () => {
    const page = markup();
    expect(page).toContain("Add an endpoint");
    expect(page).toContain("Loading…");
  });

  it("is offered to an administrator next to the voice bots, and never to a member", () => {
    const admin = navFor("admin").flatMap((section) => section.entries.map((entry) => entry.to));
    expect(admin.indexOf("/announcement-endpoints")).toBe(admin.indexOf("/voice-bots") + 1);
    expect(offers("admin", "/announcement-endpoints")).toBe(true);
    expect(offers("member", "/announcement-endpoints")).toBe(false);
  });
});
