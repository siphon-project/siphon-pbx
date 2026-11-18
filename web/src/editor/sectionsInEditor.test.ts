// The flow designer writes to other sections from inside the editor: a schedule, queue or prompt made in the
// drawer, an override made, renamed or flipped. A member granted flows only picks what exists; an
// administrator, and a member who holds the section, still make and change them.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import type { Section } from "../api/types";
import { type Directory, emptyDirectory } from "../directory";
import type { Block, Flow, FlowNode } from "../flow/model";
import { EVERYTHING, NO_SECTIONS, setAccess } from "../sections";
import { BlockForm } from "./BlockForm";
import { resourceKind, sectionOf } from "./drawer";

afterEach(() => setAccess(EVERYTHING));

const directory: Directory = {
  ...emptyDirectory(),
  loaded: true,
  schedules: [{ id: "s1", name: "Office hours", summary: ["Mon-Fri 09:00-17:30"], holidays: [], weekly: [], override: null } as unknown as Directory["schedules"][number]],
  prompts: [{ id: "p1", name: "Welcome", duration_ms: 1000, sample_rate: 8000, channels: 1, size_bytes: 1, created_at: "" }],
  queues: [{ id: "q1", name: "Support", max_wait_secs: 120, members: [] } as unknown as Directory["queues"][number]],
  toggles: [{ id: "t1", name: "Night service", on: false, changed_at: "", used_in: [] }],
};

function inspector(block: Block): string {
  const node: FlowNode = { id: "n", position: { x: 0, y: 0 }, block };
  const flow: Flow = { name: "Main line", nodes: [node], edges: [] };
  return renderToStaticMarkup(createElement(BlockForm, { node, flow, directory, onChange: () => {}, onPick: () => {} }));
}

const as = (...sections: Section[]) => setAccess({ ...NO_SECTIONS, sections });

describe("which section the drawer writes to", () => {
  it("is schedules, queues and prompts for what a block can make", () => {
    expect(sectionOf(resourceKind("schedule"))).toBe("schedules");
    expect(sectionOf(resourceKind("queue"))).toBe("queues");
    for (const field of ["prompt", "invalid_prompt", "announcement"] as const) expect(sectionOf(resourceKind(field))).toBe("prompts");
  });
});

describe("a schedule block", () => {
  const block: Block = { type: "time_schedule", schedule: "s1" };

  it("lets an administrator change the one it names and make a new one", () => {
    setAccess(EVERYTHING);
    const markup = inspector(block);
    expect(markup).toContain("Office hours");
    expect(markup).toContain("Edit schedule");
    expect(markup).not.toContain("needs the schedules section");
  });

  it("lets a flows member pick the schedule but neither change it nor make one, and says why", () => {
    as("flows");
    const markup = inspector(block);
    expect(markup).toContain("Office hours");
    expect(markup).toContain("needs the schedules section");
    expect(markup).not.toContain('class="btn small"');
  });

  it("lets a member who also holds the schedules section make and change them", () => {
    as("flows", "schedules");
    const markup = inspector(block);
    expect(markup).toContain('class="btn small"');
    expect(markup).not.toContain("needs the schedules section");
  });
});

describe("a queue and a prompt", () => {
  it("are picked but not made by a member without their section, and made with it", () => {
    const queue: Block = { type: "queue", queue: "q1", breakout_key: null };
    const announcement: Block = { type: "announcement", prompt: "p1" };
    as("flows");
    expect(inspector(queue)).toContain("needs the queues section");
    expect(inspector(announcement)).toContain("needs the prompts section");
    // A section is its own: queues does not unlock prompts.
    as("flows", "queues");
    expect(inspector(queue)).not.toContain("needs the queues section");
    expect(inspector(announcement)).toContain("needs the prompts section");
    as("flows", "prompts");
    expect(inspector(announcement)).not.toContain("needs the prompts section");
    setAccess(EVERYTHING);
    expect(inspector(queue)).not.toContain("needs the queues section");
    expect(inspector(announcement)).not.toContain("needs the prompts section");
  });
});

describe("an override block", () => {
  const block: Block = { type: "override", toggle: "t1" };

  it("lets an administrator name and flip the override, and a flows member only see it", () => {
    setAccess(EVERYTHING);
    const open = inspector(block);
    expect(open).not.toContain("readOnly");
    expect(open).not.toContain('role="switch" aria-checked="false" aria-label="Set Night service to override" disabled');
    expect(open).toContain("Flipping it applies at once");

    as("flows");
    const closed = inspector(block);
    expect(closed).toContain("readOnly");
    expect(closed).toContain('aria-label="Set Night service to override" disabled');
    expect(closed).toContain("needs the schedules section");
    expect(closed).toContain("Night service");
  });

  it("cannot make a new override for a flows member, and can for one holding schedules", () => {
    const none: Block = { type: "override", toggle: "" };
    as("flows");
    const refused = inspector(none);
    expect(refused).toContain("Make a new override");
    expect(refused).toMatch(/disabled=""[^>]*>\s*(<svg.*?<\/svg>)?\s*Make a new override/s);
    as("flows", "schedules");
    expect(inspector(none)).not.toMatch(/disabled=""[^>]*>\s*(<svg.*?<\/svg>)?\s*Make a new override/s);
  });

  it("is the same for the block that sets one", () => {
    const set: Block = { type: "set_override", toggle: "", state: "on" };
    const empty = { ...directory, toggles: [] };
    const node: FlowNode = { id: "n", position: { x: 0, y: 0 }, block: set };
    const render = () =>
      renderToStaticMarkup(createElement(BlockForm, { node, flow: { name: "x", nodes: [node], edges: [] }, directory: empty, onChange: () => {}, onPick: () => {} }));
    as("flows");
    expect(render()).toContain("needs the schedules section");
    setAccess(EVERYTHING);
    expect(render()).not.toContain("needs the schedules section");
  });
});
