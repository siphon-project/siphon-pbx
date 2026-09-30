import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { VoiceBots } from "./VoiceBots";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the voice bots page", () => {
  /**
   * The page's first render, before anything has been read: the notice and the primary action are there
   * from the start. Effects do not run in a static render, so the list is still `null` here and the table
   * and the empty state are not reachable — everything asserted below is copy that does not wait on the
   * server, which is the point of asserting it.
   */
  function markup(): string {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("[]", { status: 200 })),
    );
    return renderToStaticMarkup(createElement(VoiceBots));
  }

  it("says plainly that nothing here is required, and what a call without a bot does", () => {
    const page = markup();
    expect(page).toContain("Nothing here is required");
    expect(page).toContain("take their unavailable output");
  });

  /** The disclosure this page exists to carry. A caller's own voice leaving the machine is a bigger thing
   *  to agree to than a prompt's text, and it must be said before anything is set up rather than after. */
  it("says the caller's own voice leaves the machine, and what does not", () => {
    const page = markup();
    expect(page).toContain("everything the caller says");
    expect(page).toContain("not their number");
    expect(page).toContain("no key of yours is sent to it");
  });

  /** The compatibility rule, said before a refusal has to explain it. */
  it("says what a voice block that names no bot does, and that a second bot changes it", () => {
    const page = markup();
    expect(page).toContain("goes to the one bot there is while there is exactly one");
    expect(page).toContain("before adding a second bot");
  });

  /**
   * The naming rule: a bot on a WebSocket address is one of the two kinds of bot there will be, not an
   * escape hatch, not a legacy path and not an advanced mode. Copy framed that way would tell an
   * administrator to expect a better kind, and there is nothing here to send them to.
   */
  it("never words the bot's address as a legacy, custom, external or advanced way of doing it", () => {
    const page = markup().toLowerCase();
    expect(page).not.toContain("legacy");
    expect(page).not.toContain("custom");
    expect(page).not.toContain("advanced");
    expect(page).not.toContain("external");
    // The positive control: the page does say where a bot lives, so the absences above are about how that
    // is worded rather than about a page that never mentions it.
    expect(page).toContain("websocket address the media engine dials");
  });

  /** "Endpoint" is an attribute of a bot, never the noun. The page is Voice bots, not Bot endpoints. */
  it("names the record after the bot rather than after its endpoint", () => {
    const page = markup();
    expect(page).toContain("Voice bots");
    expect(page).toContain("A bot is a name you pick it out by");
    expect(page.toLowerCase()).not.toContain("endpoint");
  });

  it("offers to add a bot from the moment the page opens", () => {
    expect(markup()).toContain("Add a bot");
  });

  it("says it is still reading rather than showing an empty table", () => {
    expect(markup()).toContain("Loading…");
  });
});
