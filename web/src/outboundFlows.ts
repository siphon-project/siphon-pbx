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

/** The organisation's flows, read once when the component shows. Empty until they arrive, and when they
 *  cannot be read, which the picker shows as no flows to choose rather than as an error. */
export function useFlows(): FlowSummary[] {
  const [flows, setFlows] = useState<FlowSummary[]>([]);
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
