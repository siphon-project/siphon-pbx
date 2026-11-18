import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { mayAddEndpoints } from "../announcementEndpoint";
import { AnnouncementEndpoints, NOT_ALLOWED, ProvidedEndpoint } from "./AnnouncementEndpoints";
import { navFor, offers } from "../nav";
import { EVERYTHING, NO_SECTIONS } from "../sections";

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
    const admin = navFor(EVERYTHING).flatMap((section) => section.entries.map((entry) => entry.to));
    expect(admin.indexOf("/announcement-endpoints")).toBe(admin.indexOf("/voice-bots") + 1);
    expect(offers(EVERYTHING, "/announcement-endpoints")).toBe(true);
    expect(offers(NO_SECTIONS, "/announcement-endpoints")).toBe(false);
    // The positive control: the section that owns it is what offers it to a member.
    expect(offers({ ...NO_SECTIONS, sections: ["data_sharing"] }, "/announcement-endpoints")).toBe(true);
  });
});

describe("the operator's endpoint on an organisation's page", () => {
  const provided = {
    id: "00000000-0000-4000-8000-0000000000d1",
    name: "Announcements",
    organisations_may_add_endpoints: false,
  };

  it("is shown by name, read only, with a Test and nothing of where it is", () => {
    const shown = renderToStaticMarkup(createElement(ProvidedEndpoint, { provided, tried: undefined, onTest: () => {} }));
    expect(shown).toContain("Provided by the operator");
    expect(shown).toContain("Announcements");
    expect(shown).toContain("read only");
    expect(shown).toContain(">Test<");
    expect(shown).not.toContain("Remove");
    expect(shown).not.toContain("https://");
    expect(shown).not.toContain(provided.id);
  });

  it("says what a test found, and that one is running", () => {
    const plays = renderToStaticMarkup(
      createElement(ProvidedEndpoint, { provided, tried: { ok: true, duration_ms: 1500, sample_rate: 8000, channels: 1 }, onTest: () => {} }),
    );
    expect(plays).toContain("plays");
    const running = renderToStaticMarkup(createElement(ProvidedEndpoint, { provided, tried: null, onTest: () => {} }));
    expect(running).toContain("Testing…");
  });

  it("holds adding back only when the operator says organisations may not", () => {
    expect(mayAddEndpoints(null)).toBe(true);
    expect(mayAddEndpoints({ ...provided, organisations_may_add_endpoints: true })).toBe(true);
    expect(mayAddEndpoints(provided)).toBe(false);
    expect(NOT_ALLOWED).toContain("only one organisations use");
  });
});
