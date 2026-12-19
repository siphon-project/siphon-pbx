import { afterEach, describe, expect, it, vi } from "vitest";
import type { Prompt } from "./api/types";
import { allowDirectory, fromChoices, refresh, withRecord } from "./directory";

function prompt(id: string, name: string, durationMs = 2000): Prompt {
  return {
    id,
    name,
    duration_ms: durationMs,
    sample_rate: 16000,
    channels: 1,
    size_bytes: 44 + (durationMs / 1000) * 32000,
    created_at: "2026-09-15T09:00:00Z",
  };
}

describe("a record the API answered with, put into the directory", () => {
  it("joins the end of the list when it is new, so a block can show it before the list is loaded again", () => {
    const list = [prompt("welcome", "Welcome"), prompt("closed", "Closed")];
    expect(withRecord(list, prompt("menu", "Menu")).map((entry) => entry.id)).toEqual(["welcome", "closed", "menu"]);
  });

  it("takes the place of the record with its id when that one changed, keeping the order", () => {
    const list = [prompt("welcome", "Welcome"), prompt("closed", "Closed")];
    const replaced = withRecord(list, prompt("welcome", "Welcome", 4500));
    expect(replaced.map((entry) => entry.id)).toEqual(["welcome", "closed"]);
    expect(replaced[0]?.duration_ms).toBe(4500);
    expect(replaced[1]).toBe(list[1]);
  });

  it("leaves the list it was given as it was", () => {
    const list = [prompt("welcome", "Welcome")];
    withRecord(list, prompt("menu", "Menu"));
    withRecord(list, prompt("welcome", "Hello"));
    expect(list).toEqual([prompt("welcome", "Welcome")]);
  });
});

describe("the directory for somebody who may not load it", () => {
  afterEach(() => {
    allowDirectory("lists");
    vi.unstubAllGlobals();
  });

  it("asks the API nothing for a member, and every list for an administrator", async () => {
    const fetch = vi.fn(async () => new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } }));
    vi.stubGlobal("fetch", fetch);
    allowDirectory("none");
    await refresh();
    expect(fetch).not.toHaveBeenCalled();
    // The same refresh, allowed, asks: the silence above was the refusal, not a refresh that does nothing.
    allowDirectory("lists");
    await refresh();
    expect(fetch).toHaveBeenCalled();
  });

  it("loads a member granted flows from the one read-only route and from no list", async () => {
    const choices = {
      extensions: [{ number: "201", name: "Reception", mailbox: null }],
      prompts: [{ id: "p1", name: "Welcome", duration_ms: 1000 }],
      mailboxes: [{ id: "m1", name: "Sales", extension: null, has_greeting: true }],
      schedules: [{ id: "s1", name: "Office hours", summary: ["Mon-Fri 08:30-17:30"], holidays: 2 }],
      toggles: [{ id: "t1", name: "Closed", on: false }],
      feature_codes: [{ code: "*72", name: "Divert" }],
      queues: [{ id: "q1", name: "Support", members: ["201"], bots: ["bot-1"], max_wait_secs: 120 }],
      trunks: [{ id: "k1", name: "Carrier" }],
      voice_bots: [{ id: "b1", name: "Assistant" }],
      announcement_endpoints: [{ id: "e1", name: "Weather" }],
      provided_announcement_endpoint: { id: "e2", name: "Provided", organisations_may_add_endpoints: true },
      provided_voice_bot: null,
      transfer_destinations: [{ name: "sales", description: "The sales desk" }],
      flows: [{ id: "f1", name: "Dutch line", direction: "inbound" as const, live_version: 2, default_outbound: false }],
      numbers: [{ from: "+15550100", to: "+15550100" }],
    };
    const fetch = vi.fn(async () => new Response(JSON.stringify(choices), { status: 200, headers: { "Content-Type": "application/json" } }));
    vi.stubGlobal("fetch", fetch);
    allowDirectory("choices");
    await refresh();
    const requested = (fetch.mock.calls as unknown as [string][]).map(([url]) => String(url));
    expect(requested).toHaveLength(1);
    expect(requested[0]).toContain("/directory");
    const built = fromChoices(choices);
    expect(built.queues[0]?.members.map((member) => member.extension)).toEqual(["201", undefined]);
    // The control for the line above: the second agent is the voice bot, named by `bot` and by no extension.
    expect(built.queues[0]?.members.map((member) => member.bot)).toEqual([undefined, "bot-1"]);
    expect(built.schedules[0]?.holidays).toHaveLength(2);
    expect(built.schedules[0]?.summary).toEqual(["Mon-Fri 08:30-17:30"]);
    expect(built.mailboxes[0]?.greeting).not.toBeNull();
    expect(built.trunks).toEqual([{ id: "k1", name: "Carrier" }]);
    expect(built.flows.map((flow) => [flow.name, flow.direction, flow.live_version])).toEqual([["Dutch line", "inbound", 2]]);
    expect(built.providedAnnouncementEndpoint.map((endpoint) => endpoint.id)).toEqual(["e2"]);
    // The numbers a picker needs, and nothing of which trunk holds them.
    expect(built.numbers.map((entry) => [entry.from, entry.to, entry.trunk])).toEqual([["+15550100", "+15550100", null]]);
  });
});

describe("the directory for a member who holds sections beside flows", () => {
  afterEach(() => {
    allowDirectory("lists");
    vi.unstubAllGlobals();
  });

  it("reads the parts they hold from their own lists, so a page of that section shows real records", async () => {
    const fetch = vi.fn(async () => new Response(JSON.stringify([]), { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    allowDirectory("lists", ["prompts", "queues"]);
    await refresh();
    const requested = (fetch.mock.calls as unknown as [string][]).map(([url]) => String(url)).sort();
    expect(requested).toEqual(["/api/v1/prompts", "/api/v1/queues"]);
  });

  it("asks the read-only route only for the parts left, and not at all when they hold every one", async () => {
    const fetch = vi.fn(async () => new Response("[]", { status: 200 }));
    vi.stubGlobal("fetch", fetch);
    allowDirectory("choices", ["prompts"]);
    await refresh("prompts");
    expect((fetch.mock.calls as unknown as [string][]).map(([url]) => String(url))).toEqual(["/api/v1/prompts"]);
  });
});
