// Which flows a go to flow block may hand a call to, and what it says about the one it names: the pure half
// of its picker, so it can be tested without rendering anything.

import type { FlowDirection, FlowSummary } from "./api/types";
import type { Flow } from "./flow/model";

/**
 * Which way the calls of a flow go, for a draft the server has not summarised: the same rule the server
 * applies to a flow with no published version. An `inbound` block makes it inbound, otherwise an `outbound`
 * block makes it outbound, otherwise inbound, so an outbound block left unconnected on an inbound flow's
 * canvas does not turn it round.
 */
export function directionOf(flow: Flow): FlowDirection {
  if (flow.nodes.some((node) => node.block.type === "inbound")) return "inbound";
  return flow.nodes.some((node) => node.block.type === "outbound") ? "outbound" : "inbound";
}

/**
 * The way the flow being edited goes: what the server says of it (its live version's entry, else its draft's),
 * and only for a flow it has no summary of, the draft in hand.
 */
export function directionOfEdited(flows: FlowSummary[], own: string | undefined, draft: Flow): FlowDirection {
  const summary = own ? flows.find((candidate) => candidate.id === own) : undefined;
  return summary ? summary.direction : directionOf(draft);
}

export interface FlowChoice {
  id: string;
  name: string;
  /** Whether a version of it is live. A call is handed to the live version, so one that has none is
   *  unavailable to a call handed to it. */
  live: boolean;
}

/**
 * The flows a block in `own` may name: the organisation's other flows that go the same way. The flow itself
 * is left out, and so is every flow going the other way, because the validator refuses both at publish.
 */
export function flowChoices(flows: FlowSummary[], direction: FlowDirection, own: string): FlowChoice[] {
  return flows
    .filter((candidate) => candidate.id !== own && candidate.direction === direction)
    .map((candidate) => ({ id: candidate.id, name: candidate.name, live: candidate.live_version !== null }));
}

/** What a block naming `flow` points at: nothing, a flow the organisation has, or one it no longer has. */
export type FlowTarget = { state: "none" } | { state: "found"; flow: FlowSummary } | { state: "missing" };

export function flowTarget(flows: FlowSummary[], flow: string): FlowTarget {
  if (!flow) return { state: "none" };
  const found = flows.find((candidate) => candidate.id === flow);
  return found ? { state: "found", flow: found } : { state: "missing" };
}

/** The name of the flow a go to flow block names, as a line on its card. Never the id: one the organisation
 *  no longer has is said as that. */
export function flowLabel(flows: FlowSummary[], flow: string): string {
  const target = flowTarget(flows, flow);
  if (target.state === "none") return "no flow";
  return target.state === "found" ? target.flow.name : "a flow that is gone";
}
