// What a simulated call looks like on the canvas of the flow being edited.
//
// A call that reaches a go to flow block carries on in another flow, and the trace then names that flow's
// blocks. Block ids are only unique within a flow, so the lines after an `entered_flow` for another flow
// are not drawn here: highlighting them would light up whichever block of this flow happens to share an id.
// The trace is the authority, because the simulation's `path` is block ids alone.

import type { TraceEntry } from "../api/types";

export interface PathView {
  /** Where each block of this flow came in the call, counting only blocks of this flow. */
  steps: Map<string, number>;
  /** `block:port` of every cable the call went out along. */
  edges: Set<string>;
  /** The ports the call left each block through. */
  ports: Map<string, string[]>;
  /** The blocks that handed the call to another flow, with the flow and the version of it the call entered. */
  handedOver: Map<string, { flow: string; version: number }>;
}

/** The path of a call through the flow `own`, from the trace of a simulation of it. */
export function pathThrough(trace: TraceEntry[], own: string): PathView {
  const view: PathView = { steps: new Map(), edges: new Set(), ports: new Map(), handedOver: new Map() };
  let index = 0;
  let last: string | null = null;
  let here = true;
  for (const entry of trace) {
    if (entry.step === "entered_flow") {
      if (here && last && entry.flow !== own && !view.handedOver.has(last)) {
        view.handedOver.set(last, { flow: entry.flow, version: entry.version });
      }
      here = entry.flow === own;
      last = null;
    } else if (!here) {
      continue;
    } else if (entry.step === "entered" && entry.node) {
      index += 1;
      if (!view.steps.has(entry.node)) view.steps.set(entry.node, index);
      last = entry.node;
    } else if (entry.step === "left" && last) {
      view.ports.set(last, [...(view.ports.get(last) ?? []), entry.port]);
      view.edges.add(`${last}:${entry.port}`);
    }
  }
  return view;
}
