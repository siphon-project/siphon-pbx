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
    const page = markup();
    expect(page).toContain("Nothing here is required");
    expect(page).toContain("records and uploads prompts exactly as it always did");
  });

  /** This page's notice used to say "No call audio and no caller information is sent anywhere", which was
   *  true when the only thing a provider did was speak a prompt. Recognising speech sends the callers' own
   *  voices, so that sentence had to go rather than be qualified — a disclosure that is nearly right is
   *  worse than none. What replaces it says the three things are different from each other, which is the
   *  fact an administrator needs before setting any of them up. */
  it("says the three things do not send the same thing, and no longer claims no call audio is sent", () => {
    const page = markup();
    expect(page).toContain("what leaves this machine is not the same for each");
    expect(page).toContain("speaking a prompt sends the text you type");
    expect(page).toContain("recognising speech sends the recorded audio of a call");
    expect(page).toContain("a language model sends what was said on it");
    expect(page).toContain("playing it needs no network at all");
    // The old claim must not survive anywhere on the page, in any casing.
    expect(page.toLowerCase()).not.toContain("no call audio");
    expect(page.toLowerCase()).not.toContain("no caller information");
  });

  /** The user's rule: transcripts are opt-in per flow, never global. The page must not read as though
   *  configuring a recogniser starts anything, because it does not — a Transcribe step in a flow does. */
  it("says a recogniser is used only by a flow with a Transcribe step in it", () => {
    const page = markup();
    expect(page).toContain("Transcribe");
    // Nothing here may read as a switch that transcribes calls generally.
    expect(page.toLowerCase()).not.toContain("all calls are transcribed");
    expect(page.toLowerCase()).not.toContain("every call is transcribed");
  });

  /** Drafting is the fourth thing a provider can be set up for, and the only one of the model kinds that
   *  no call ever reaches. The page has to say so, or the Transcribe sentence reads as covering it. */
  it("says what the flow copilot sends, and that no call uses it", () => {
    const page = markup();
    expect(page).toContain("drafting a call flow sends what you type in the copilot");
    expect(page).toContain("used only when someone asks the copilot for a draft");
  });

  it("offers to add a provider from the moment the page opens", () => {
    expect(markup()).toContain("Add a provider");
  });

  it("has a place for the recognisers and language models, not only the voices", () => {
    const page = markup();
    expect(page).toContain("Voices");
    expect(page).toContain("Recognisers and language models");
  });
});
