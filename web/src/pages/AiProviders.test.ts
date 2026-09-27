import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AiProviders } from "./AiProviders";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the AI providers page", () => {
  /** The page's first render, before anything has been read: the notice is there from the start. */
  function markup(): string {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("[]", { status: 200 })),
    );
    return renderToStaticMarkup(createElement(AiProviders));
  }

  it("says plainly that nothing here is required", () => {
    // A PBX has to work air-gapped, so "no provider" must read as the normal state and not as unfinished
    // setup.
    const page = markup();
    expect(page).toContain("Nothing here is required");
    expect(page).toContain("records and uploads prompts exactly as it always did");
  });

  it("says what leaves the machine, and does not overstate what this does", () => {
    const page = markup();
    expect(page).toContain("the text you type");
    expect(page).toContain("No call audio and no caller information is sent");
    expect(page).toContain("playing it needs no network at all");
    // Scoped to writing prompts, so the later features that would send a caller's voice cannot be read
    // as already covered by this wording.
    expect(page).toContain("writing a prompt instead of recording one");
  });

  it("offers to add a provider from the moment the page opens", () => {
    // Only what the first render shows is asserted here: this runner has no DOM, so the tables and the
    // empty states, which appear once the API has answered, are not reachable from it. The wording an
    // administrator chooses between lives in `aiProviders.ts` and is tested there.
    expect(markup()).toContain("Add a provider");
  });
});
