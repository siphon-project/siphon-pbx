import { afterEach, describe, expect, it, vi } from "vitest";
import type { Prompt } from "./api/types";
import { allowDirectory, refresh, withRecord } from "./directory";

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
    allowDirectory(true);
    vi.unstubAllGlobals();
  });

  it("asks the API nothing for a member, and every list for an administrator", async () => {
    const fetch = vi.fn(async () => new Response("[]", { status: 200, headers: { "Content-Type": "application/json" } }));
    vi.stubGlobal("fetch", fetch);
    allowDirectory(false);
    await refresh();
    expect(fetch).not.toHaveBeenCalled();
    // The same refresh, allowed, asks: the silence above was the refusal, not a refresh that does nothing.
    allowDirectory(true);
    await refresh();
    expect(fetch).toHaveBeenCalled();
  });
});
