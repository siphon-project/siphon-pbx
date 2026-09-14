// Changes to the flow document that plug a cable in: a cable let go of on a block's input jack, and
// one let go of over empty canvas, which brings the block picked for it.

import type { HandleType } from "@xyflow/react";
import { type Block, type Flow, newNodeId, type Position, ports } from "../flow/model";

/** The output port a cable leaves from. */
export interface CableEnd {
  node: string;
  port: string;
}

/** What React Flow reports when a cable is let go of: the jack it came from, and the block it reached. */
export interface CableRelease {
  fromHandle: { nodeId: string; id?: string | null; type: HandleType } | null;
  toNode: { id: string } | null;
}

/**
 * The flow with `from` plugged into `to`. A port carries one cable, so the one it had is replaced. A
 * port the flow no longer has, such as one undone while the picker was open, takes no cable.
 */
export function wire(flow: Flow, from: CableEnd, to: string): Flow {
  const source = flow.nodes.find((node) => node.id === from.node);
  if (!source || !ports(source.block).includes(from.port)) return flow;
  const others = flow.edges.filter((edge) => !(edge.from === from.node && edge.port === from.port));
  return { ...flow, edges: [...others, { from: from.node, port: from.port, to }] };
}

/** The flow with `block` added at `position` under an id no block has, and `from` plugged into it if given. */
export function placeBlock(flow: Flow, block: Block, position: Position, from?: CableEnd): { flow: Flow; id: string } {
  const id = newNodeId(flow, block.type);
  const added = { ...flow, nodes: [...flow.nodes, { id, position, block }] };
  return { flow: from ? wire(added, from, id) : added, id };
}

/**
 * The output port of a cable let go of over empty canvas, which opens the picker. A cable from an input
 * jack, or one let go of at a jack or over a block, gives null: React Flow handles those as ever.
 */
export function looseCable(release: CableRelease, overEmptyCanvas: boolean): CableEnd | null {
  const handle = release.fromHandle;
  if (!overEmptyCanvas || release.toNode || handle?.type !== "source" || !handle.id) return null;
  return { node: handle.nodeId, port: handle.id };
}
