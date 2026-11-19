// The outbound flows an extension may be given as its own: the organisation's flows that start at an Outbound
// block. The server is what holds the choice to that, so this only has to offer the right ones.

import { useEffect, useState } from "react";
import { api } from "./api/client";
import type { FlowSummary } from "./api/types";

/** One choice in a picker of outbound flows. */
export interface OutboundFlowChoice {
  value: string;
  label: string;
}

/** The choices for a picker whose stored value is `current`: every outbound flow by name, and `current` too
 *  when it is not one of them (a flow gone from the list in the meantime), so it is not shown as the default. */
export function outboundFlowChoices(flows: FlowSummary[], current: string | null): OutboundFlowChoice[] {
  const choices = flows
    .filter((flow) => flow.direction === "outbound")
    .map((flow) => ({
      value: flow.id,
      label: flow.live_version === null ? `${flow.name} (not published)` : flow.name,
    }))
    .sort((left, right) => left.label.localeCompare(right.label));
  if (current && !choices.some((choice) => choice.value === current)) {
    choices.unshift({ value: current, label: "A flow that is no longer listed" });
  }
  return choices;
}

/** The organisation's flows, read once when the component shows. Null until they arrive, and when they
 *  cannot be read (a viewer who may not read flows). */
export function useFlows(): FlowSummary[] | null {
  const [flows, setFlows] = useState<FlowSummary[] | null>(null);
  useEffect(() => {
    let current = true;
    api.flows.list().then(
      (listed) => {
        if (current) setFlows(listed);
      },
      () => {},
    );
    return () => {
      current = false;
    };
  }, []);
  return flows;
}

/** What the organisation's own outbound flow is, as far as this viewer can tell. The flow list says which flow
 *  it is (`default_outbound`), so anybody who can read the list knows; a viewer who cannot does not. */
export type OrganisationOutbound =
  | { state: "unknown" }
  | { state: "none" }
  | { state: "flow"; name: string; live: boolean };

/** The organisation's outbound flow from the flow list: the flow flagged as the default, none chosen when the
 *  list is read and none is flagged, and unknown when the list could not be read (`null`). */
export function organisationOutbound(flows: FlowSummary[] | null): OrganisationOutbound {
  if (flows === null) return { state: "unknown" };
  const chosen = flows.find((flow) => flow.default_outbound);
  return chosen ? { state: "flow", name: chosen.name, live: chosen.live_version !== null } : { state: "none" };
}

/** The first option of an extension's outbound flow picker: the choice of having none of its own, naming the
 *  flow it then runs, or saying that there is none. */
export function organisationDefaultLabel(organisation: OrganisationOutbound): string {
  switch (organisation.state) {
    case "flow":
      return `The organisation's: ${organisation.name}${organisation.live ? "" : " (not published)"}`;
    case "none":
      return "The organisation's (none chosen)";
    default:
      return "The organisation's outbound flow";
  }
}

/** The line under the picker about the organisation's flow: where it is set, and what none chosen means. */
export function organisationDefaultHint(organisation: OrganisationOutbound): string {
  switch (organisation.state) {
    case "none":
      return "No outbound flow is chosen for the organisation, so calls from an extension with none of its own are refused.";
    case "flow":
      return "The organisation's flow is the default for calls out. It is chosen on the Flows page.";
    default:
      return "Which flow that is is chosen on the Flows page.";
  }
}

/** How many of the extensions run `flow` as their own outbound flow. */
export function extensionsUsingFlow(extensions: { outbound_flow_id: string | null }[], flow: string): number {
  return extensions.filter((extension) => extension.outbound_flow_id === flow).length;
}
