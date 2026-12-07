// A 403 in the console is a bug: a member is never sent to a route their groups do not grant. A pretend
// server holds the route-to-section table (the Rust side keeps its own, in crates/siphon-pbx-api/src/section.rs,
// and a sweep there checks it against the router), answers what it would and records what it refused.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import memberSession from "./api/member-session.fixture.json";
import type { Me, Section } from "./api/types";
import { allowDirectory, clearDirectory, refresh } from "./directory";
import { directorySource, listedParts } from "./nav";
import { Settings } from "./pages/Settings";
import { Prompts } from "./pages/Prompts";
import { type Access, EVERYTHING, accessOf, setAccess } from "./sections";

/** The section a route belongs to, or "admin" for what no group can grant. */
function sectionOfRoute(path: string): Section | "admin" | "open" {
  const table: [string, Section | "admin"][] = [
    ["/directory", "flows"],
    ["/flows", "flows"],
    ["/schedules", "schedules"],
    ["/toggles", "schedules"],
    ["/prompts", "prompts"],
    ["/queues", "queues"],
    ["/extensions", "extensions"],
    ["/mailboxes", "mailboxes"],
    ["/feature-codes", "feature_codes"],
    ["/trunks", "trunks"],
    ["/organisation", "settings"],
    ["/system", "settings"],
    ["/mail", "settings"],
    ["/teams", "integrations"],
    ["/arnacon", "integrations"],
    ["/settings/transfer-destinations", "integrations"],
    ["/settings/access", "admin"],
    ["/voice-bots", "data_sharing"],
    ["/provided-voice-bot", "data_sharing"],
    ["/announcement-endpoints", "data_sharing"],
    ["/ai", "data_sharing"],
    ["/transcriber", "data_sharing"],
    ["/recording-delivery", "data_sharing"],
    ["/users", "admin"],
    ["/permission-groups", "admin"],
    ["/captures", "admin"],
    ["/tokens", "admin"],
  ];
  return table.find(([prefix]) => path === prefix || path.startsWith(`${prefix}/`))?.[1] ?? "open";
}

const BODIES: Record<string, unknown> = {
  "/directory": {
    extensions: [], prompts: [], mailboxes: [], schedules: [], toggles: [], feature_codes: [], queues: [], trunks: [],
    voice_bots: [], announcement_endpoints: [], provided_voice_bot: null, transfer_destinations: [],
    provided_announcement_endpoint: null, flows: [], numbers: [],
  },
  "/provided-voice-bot": null,
  "/settings/transfer-destinations": { destinations: [] },
};

/** Run the directory's load for `access` against the pretend server: the routes asked, and the ones refused. */
async function load(access: Access, source: "lists" | "choices" | "none", filtered = true) {
  const asked: string[] = [];
  const refused: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      const path = String(url).replace("/api/v1", "");
      asked.push(path);
      const needs = sectionOfRoute(path);
      const allowed = access.administrator || needs === "open" || (needs !== "admin" && access.sections.includes(needs));
      if (!allowed) refused.push(path);
      return new Response(JSON.stringify(BODIES[path] ?? []), { status: allowed ? 200 : 403 });
    }),
  );
  clearDirectory();
  allowDirectory(source, filtered ? listedParts(access) : undefined);
  await refresh();
  return { asked, refused };
}

afterEach(() => {
  allowDirectory("lists");
  setAccess(EVERYTHING);
  clearDirectory();
  vi.unstubAllGlobals();
});

const member = (...sections: Section[]): Access => ({ administrator: false, sections, zone: null });
const meOf = (sections: Section[]): Me => ({ ...(memberSession as Me), user: { ...(memberSession as Me).user!, sections } });

describe("the directory, for every shape of member", () => {
  const shapes: Section[][] = [[], ["flows"], ["prompts"], ["schedules", "queues"], ["flows", "schedules"], ["settings", "calls", "recordings", "mailboxes"], ["data_sharing", "integrations", "trunks", "feature_codes", "extensions"]];

  for (const sections of shapes) {
    it(`asks no route that a member holding [${sections.join(", ")}] is refused`, async () => {
      const me = meOf(sections);
      const access = accessOf(me);
      const { asked, refused } = await load(access, directorySource(me));
      expect(refused).toEqual([]);
      // Reading something is possible exactly when there is a section to read it with.
      expect(asked.length > 0).toBe(sections.length > 0 && directorySource(me) !== "none");
    });
  }

  it("asks for a flows holder's other sections from their own lists, and the rest from the read-only route", async () => {
    const me = meOf(["flows", "prompts"]);
    const { asked } = await load(accessOf(me), directorySource(me));
    expect(asked.sort()).toEqual(["/directory", "/prompts"]);
  });

  it("would be refused if a member were loaded as an administrator is, which is what the check exists to catch", async () => {
    // A refused list raises a toast, which needs a window.
    vi.stubGlobal("window", { setTimeout: () => 0 });
    const { refused } = await load(member(), "lists", false);
    expect(refused.length).toBeGreaterThan(0);
    expect(refused).toContain("/extensions");
    // The positive control: the same loading, as an administrator, is refused nothing.
    const everything = await load(EVERYTHING, "lists");
    expect(everything.refused).toEqual([]);
    expect(everything.asked).toContain("/extensions");
  });
});

describe("the settings page", () => {
  it("shows a member who holds settings neither the access rules nor the transfer destinations", () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 200 })));
    const me = meOf(["settings"]);
    setAccess(accessOf(me));
    const markup = renderToStaticMarkup(createElement(Settings, { me, onDefaultLocale: () => undefined }));
    expect(markup).toContain("Organisation");
    expect(markup).not.toContain("<h2>Access</h2>");
    expect(markup).not.toContain("Transfer destinations");
  });

  it("shows an administrator both, and a member who holds integrations the destinations", () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("{}", { status: 200 })));
    const admin: Me = { ...(memberSession as Me), user: { ...(memberSession as Me).user!, role: "admin", sections: [] } };
    setAccess(accessOf(admin));
    const adminMarkup = renderToStaticMarkup(createElement(Settings, { me: admin, onDefaultLocale: () => undefined }));
    expect(adminMarkup).toContain("Access");
    expect(adminMarkup).toContain("Transfer destinations");
    const both = meOf(["settings", "integrations"]);
    setAccess(accessOf(both));
    const markup = renderToStaticMarkup(createElement(Settings, { me: both, onDefaultLocale: () => undefined }));
    expect(markup).toContain("Transfer destinations");
    expect(markup).not.toContain("<h2>Access</h2>");
  });
});

describe("the prompts page", () => {
  it("offers writing a prompt from text only with the data sharing section, which speaks it", () => {
    vi.stubGlobal("fetch", vi.fn(async () => new Response("[]", { status: 200 })));
    setAccess(member("prompts"));
    expect(renderToStaticMarkup(createElement(Prompts))).not.toContain("Write a prompt");
    setAccess(member("prompts", "data_sharing"));
    expect(renderToStaticMarkup(createElement(Prompts))).toContain("Write a prompt");
  });
});
