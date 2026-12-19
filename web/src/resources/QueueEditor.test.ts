import { createElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { QueueRecord } from "../api/types";
import { allowDirectory, refresh } from "../directory";
import { QueueEditor, forSave } from "./QueueEditor";

const BOT = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

function record(members: QueueRecord["members"]): QueueRecord {
  return {
    id: "q1",
    updated_at: "2026-12-01T09:00:00Z",
    name: "Support",
    strategy: "ring_all",
    max_wait_secs: 120,
    join_when_empty: true,
    leave_when_empty: false,
    hold_music: null,
    announcements: null,
    agent_ring_secs: 20,
    agent_retry_secs: 5,
    wrap_up_secs: 15,
    members,
  };
}

/** The organisation has two extensions and one voice bot. */
async function loadedDirectory(): Promise<void> {
  const lists: Record<string, unknown> = {
    "/api/v1/extensions": [
      { number: "201", name: "Reception", mailbox: null },
      { number: "202", name: "Sales desk", mailbox: null },
    ],
    "/api/v1/voice-bots": [{ id: BOT, name: "Front desk" }],
  };
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => new Response(JSON.stringify(lists[String(url)] ?? []), { status: 200, headers: { "Content-Type": "application/json" } })),
  );
  allowDirectory("lists");
  await refresh();
}

const frame = ({ children }: { children: ReactNode }) => createElement("div", null, children);

function shown(queue: QueueRecord): string {
  return renderToStaticMarkup(createElement(QueueEditor, { record: queue, frame, onClose: () => undefined }));
}

describe("a queue's agents", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("offers the organisation's voice bots beside its free phones when adding an agent", async () => {
    await loadedDirectory();
    const markup = shown(record([{ extension: "201", priority: 1, dynamic: false }]));
    expect(markup).toContain('<optgroup label="Voice bots">');
    expect(markup).toContain(`value="bot:${BOT}"`);
    expect(markup).toContain("Front desk");
    // The control: the phone that is not yet an agent is still offered, and the one that is, is not.
    expect(markup).toContain('value="extension:202"');
    expect(markup).not.toContain('value="extension:201"');
  });

  it("shows a bot agent with its limit and no login box, and a phone agent with the login box", async () => {
    await loadedDirectory();
    const markup = shown(
      record([
        { extension: "201", priority: 1, dynamic: false },
        { bot: BOT, priority: 2, dynamic: false, max_concurrent: 3 },
      ]),
    );
    expect(markup).toContain("calls at once");
    expect(markup).toContain('value="3"');
    expect(markup).toContain("Front desk");
    expect(markup.match(/type="checkbox"/g)?.length).toBe(1);
    // A bot that is an agent is not offered again.
    expect(markup).not.toContain(`value="bot:${BOT}"`);
  });
});

describe("a queue that offers by percentage", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const members: QueueRecord["members"] = [
    { extension: "201", priority: 1, dynamic: false, weight: 70 },
    { bot: BOT, priority: 1, dynamic: false, max_concurrent: 3, weight: 30 },
  ];

  it("lists the strategy as By percentage and shows each agent's weight as its share of the total", async () => {
    await loadedDirectory();
    const weighted = { ...record(members), strategy: "weighted" as const };
    const markup = shown(weighted);
    expect(markup).toContain(">By percentage</option>");
    expect(markup).toContain('value="weighted" selected');
    expect(markup).toContain(">weight</span>");
    expect(markup).toContain('value="70"');
    expect(markup).toContain(">70%</span>");
    expect(markup).toContain(">30%</span>");
  });

  it("shares weights that do not add up to a hundred, and the last agent takes the rounding", async () => {
    await loadedDirectory();
    const thirds = {
      ...record([
        { extension: "201", priority: 1, dynamic: false, weight: 1 },
        { extension: "202", priority: 1, dynamic: false, weight: 1 },
        { bot: BOT, priority: 1, dynamic: false, max_concurrent: null, weight: 1 },
      ]),
      strategy: "weighted" as const,
    };
    const markup = shown(thirds);
    expect(markup.match(/>33%<\/span>/g)?.length).toBe(2);
    expect(markup).toContain(">34%</span>");
  });

  it("shows no weight box on a queue that offers any other way", async () => {
    await loadedDirectory();
    const markup = shown(record([{ extension: "201", priority: 1, dynamic: false }]));
    expect(markup).not.toContain(">weight</span>");
    expect(markup).not.toContain("%</span>");
  });

  it("sends weights only for a weighted queue, because the server refuses them anywhere else", () => {
    const weighted = { ...record(members), strategy: "weighted" as const };
    expect(forSave(weighted).members.map((member) => member.weight)).toEqual([70, 30]);
    const linear = { ...weighted, strategy: "linear" as const };
    expect(forSave(linear).members.every((member) => !("weight" in member))).toBe(true);
    // The rest of the member is untouched.
    expect(forSave(linear).members[1]).toEqual({ bot: BOT, priority: 1, dynamic: false, max_concurrent: 3 });
  });
});
