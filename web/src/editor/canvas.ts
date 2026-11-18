// The blocks and cables React Flow draws, built afresh from the flow document whenever it changes: a drag moves
// a block at every step, and selecting a block or simulating a call restyles them.
//
// Each block carries the size React Flow last measured for it. A node object React Flow has not seen
// before, without a size, is a block to measure again: React Flow hides it and drops its cables until
// its ResizeObserver reports, and Firefox reports a frame later, so every step of a drag would blink.

import type { NodeChange, Edge as RfEdge, Node as RfNode } from "@xyflow/react";
import type { Issue } from "../api/types";
import type { Directory } from "../directory";
import { flowLabel } from "../goToFlow";
import type { Flow } from "../flow/model";
import type { BlockNodeData } from "./BlockNode";
import { nodeSummary } from "./summary";

/// Matches .block-node in editor.css.
export const BLOCK_WIDTH = 156;

/// How far down its block the middle of the input jack sits. Matches .jack-in in editor.css.
export const INPUT_JACK_TOP = 22;

export interface Size {
  width: number;
  height: number;
}

/** What the blocks show besides the document itself. */
export interface CanvasState {
  directory: Directory;
  issues: Map<string, Issue[]>;
  selected: string | null;
  /** The simulated call: where each block on its path came in, and the ports the call left through. */
  path: { steps: Map<string, number>; ports: Map<string, string[]>; handedOver?: ReadonlyMap<string, { flow: string; version: number }> };
  /** The size React Flow last measured for each block, by node id. */
  sizes: ReadonlyMap<string, Size>;
}

/** The name of the flow the simulated call was handed to from this block, when it was. */
function handedTo(state: CanvasState, node: string): string | undefined {
  const handover = state.path.handedOver?.get(node);
  return handover ? flowLabel(state.directory.flows, handover.flow) : undefined;
}

/** The React Flow node for every block in the flow. */
export function canvasNodes(flow: Flow, state: CanvasState): RfNode<BlockNodeData>[] {
  return flow.nodes.map((node) => ({
    id: node.id,
    type: "block",
    position: node.position,
    // The card's own width, so the minimap can draw a block before it has been measured.
    width: BLOCK_WIDTH,
    measured: state.sizes.get(node.id),
    selected: node.id === state.selected,
    data: {
      node,
      summary: nodeSummary(node, state.directory),
      issues: state.issues.get(node.id) ?? [],
      step: state.path.steps.get(node.id),
      takenPorts: state.path.ports.get(node.id) ?? [],
      handedTo: handedTo(state, node.id),
      connected: flow.edges.filter((edge) => edge.from === node.id).map((edge) => edge.port),
    },
  }));
}

/**
 * The React Flow edge for every cable in the flow. A cable is named by the port it leaves from, which
 * holds at most one. `selected` is the selected cable, if any: the cables are drawn from the document,
 * so React Flow only knows a cable is selected, and Delete only removes it, if it is marked here.
 * `taken` holds the cables the simulated call went along.
 */
export function canvasEdges(flow: Flow, state: { selected: string | null; taken: ReadonlySet<string> }): RfEdge[] {
  return flow.edges.map((edge) => {
    const key = `${edge.from}:${edge.port}`;
    return {
      id: key,
      source: edge.from,
      sourceHandle: edge.port,
      target: edge.to,
      selected: key === state.selected,
      className: state.taken.has(key) ? "cable taken" : "cable",
    };
  });
}

/** Keeps each size React Flow reports, and forgets a block once React Flow removes it. */
export function rememberSizes(sizes: Map<string, Size>, changes: NodeChange<RfNode<BlockNodeData>>[]): void {
  for (const item of changes) {
    if (item.type === "dimensions" && item.dimensions) sizes.set(item.id, item.dimensions);
    else if (item.type === "remove") sizes.delete(item.id);
  }
}
