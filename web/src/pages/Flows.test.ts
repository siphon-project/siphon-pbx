// The Default column of the flow list: which outbound flow the organisation runs for calls out, how many
// extensions use another one, and which inbound flow takes the numbers no flow claims.

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { FlowSummary } from "../api/types";
import { DefaultCell } from "./Flows";

function flow(id: string, direction: "inbound" | "outbound", catchAll = false): FlowSummary {
  return {
    id,
    name: id,
    revision: 1,
    live_version: 1,
    latest_version: 1,
    numbers: [],
    ranges: [],
    catch_all: catchAll,
    draft_changed: false,
    updated_at: "2026-11-19T10:00:00Z",
    direction,
  };
}

function cell(summary: FlowSummary, options: { outbound?: string | null; mayChooseOutbound?: boolean; extensionCount?: number } = {}): string {
  return renderToStaticMarkup(
    createElement(DefaultCell, {
      flow: summary,
      outbound: options.outbound ?? null,
      mayChooseOutbound: options.mayChooseOutbound ?? true,
      extensionCount: options.extensionCount ?? 0,
      onChoose: () => undefined,
    }),
  );
}

describe("the default column", () => {
  it("says the switch is the organisation's default for calls out, which an extension can override", () => {
    const markup = cell(flow("out", "outbound"));
    expect(markup).toContain("The organisation&#x27;s default for calls out");
    expect(markup).toContain("An extension can run its own outbound flow instead");
    expect(markup).not.toContain("Calls go out through this flow");
  });

  it("turns the switch on for the default flow only", () => {
    expect(cell(flow("out", "outbound"), { outbound: "out" })).toContain('aria-checked="true"');
    expect(cell(flow("other", "outbound"), { outbound: "out" })).toContain('aria-checked="false"');
  });

  it("counts the extensions using a flow that is not the default, and none for the default itself", () => {
    expect(cell(flow("other", "outbound"), { outbound: "out", extensionCount: 2 })).toContain("2 extensions use it");
    expect(cell(flow("other", "outbound"), { outbound: "out", extensionCount: 1 })).toContain("1 extension uses it");
    expect(cell(flow("other", "outbound"), { outbound: "out", extensionCount: 0 })).not.toContain("use");
    expect(cell(flow("out", "outbound"), { outbound: "out", extensionCount: 2 })).not.toContain("extensions use it");
  });

  it("offers no switch to a viewer without the settings section", () => {
    const markup = cell(flow("out", "outbound"), { mayChooseOutbound: false });
    expect(markup).not.toContain('role="switch"');
    expect(markup).toContain("Ask an administrator for settings.");
  });

  it("marks the inbound flow that takes unclaimed numbers, and no other, without a switch", () => {
    const marked = cell(flow("front", "inbound", true));
    expect(marked).toContain("Default in");
    expect(marked).toContain("edit the Inbound block");
    expect(marked).not.toContain('role="switch"');
    expect(cell(flow("sales", "inbound", false))).not.toContain("Default in");
  });
});
