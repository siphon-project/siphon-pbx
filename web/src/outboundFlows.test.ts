import { describe, expect, it } from "vitest";
import type { FlowSummary } from "./api/types";
import { outboundFlowChoices } from "./outboundFlows";

function flow(id: string, name: string, direction: "inbound" | "outbound", live: number | null = 1): FlowSummary {
  return {
    id,
    name,
    revision: 1,
    live_version: live,
    latest_version: live,
    numbers: [],
    ranges: [],
    catch_all: false,
    draft_changed: false,
    updated_at: "2026-11-18T10:00:00Z",
    direction,
  };
}

describe("the outbound flows an extension may be given", () => {
  it("offers outbound flows by name and leaves inbound ones out", () => {
    const choices = outboundFlowChoices(
      [flow("a", "Reception", "inbound"), flow("b", "No abroad", "outbound"), flow("c", "All calls out", "outbound")],
      null,
    );
    expect(choices).toEqual([
      { value: "c", label: "All calls out" },
      { value: "b", label: "No abroad" },
    ]);
  });

  it("says a flow that was never published is not", () => {
    const choices = outboundFlowChoices([flow("b", "Draft", "outbound", null)], null);
    expect(choices).toEqual([{ value: "b", label: "Draft (not published)" }]);
  });

  it("keeps a stored flow that is no longer listed visible instead of showing it as the default", () => {
    const choices = outboundFlowChoices([flow("b", "No abroad", "outbound")], "gone");
    expect(choices[0]).toEqual({ value: "gone", label: "A flow that is no longer listed" });
    expect(choices).toHaveLength(2);
  });

  it("adds nothing for a stored flow that is listed", () => {
    expect(outboundFlowChoices([flow("b", "No abroad", "outbound")], "b")).toHaveLength(1);
  });
});
