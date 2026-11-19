import { describe, expect, it } from "vitest";
import type { FlowSummary } from "./api/types";
import {
  extensionsUsingFlow,
  organisationDefaultHint,
  organisationDefaultLabel,
  organisationOutbound,
  outboundFlowChoices,
} from "./outboundFlows";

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

describe("which flow is the organisation's outbound flow", () => {
  const flows = [flow("b", "No abroad", "outbound"), flow("c", "Draft only", "outbound", null)];

  it("names the flow the first option stands for", () => {
    expect(organisationDefaultLabel(organisationOutbound(flows, "b"))).toBe("The organisation's: No abroad");
    expect(organisationDefaultLabel(organisationOutbound(flows, "c"))).toBe("The organisation's: Draft only (not published)");
  });

  it("says when none is chosen, and what that means", () => {
    const none = organisationOutbound(flows, null);
    expect(organisationDefaultLabel(none)).toBe("The organisation's (none chosen)");
    expect(organisationDefaultHint(none)).toContain("refused");
    // The positive control: a chosen flow is not described as none.
    expect(organisationDefaultLabel(organisationOutbound(flows, "b"))).not.toContain("none chosen");
    expect(organisationDefaultHint(organisationOutbound(flows, "b"))).not.toContain("refused");
  });

  it("does not claim to know what a viewer without the settings section cannot read", () => {
    const unknown = organisationOutbound(flows, undefined);
    expect(unknown.state).toBe("unknown");
    expect(organisationDefaultLabel(unknown)).toBe("The organisation's outbound flow");
    expect(organisationDefaultLabel(unknown)).not.toContain("none chosen");
    expect(organisationOutbound(flows, "gone").state).toBe("unknown");
  });

  it("counts the extensions that run a flow of their own", () => {
    const extensions = [{ outbound_flow_id: "b" }, { outbound_flow_id: null }, { outbound_flow_id: "b" }];
    expect(extensionsUsingFlow(extensions, "b")).toBe(2);
    expect(extensionsUsingFlow(extensions, "c")).toBe(0);
  });
});
