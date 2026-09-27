// Changes to the flow document that plug a cable in: a cable let go of on a block's input jack, and
// one let go of over empty canvas, which brings the block picked for it. Also the other side of it:
// unplugging the cables of the ports a block loses when its settings change.

import type { HandleType } from "@xyflow/react";
import { type Block, type Flow, type FlowNode, newNodeId, type Position, ports } from "../flow/model";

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

/**
 * The flow with `node`'s block as the inspector has just left it, its cables kept in step with its
 * ports.
 *
 * Some blocks get their outputs from their own settings: one port per match case, one per menu
 * option, a queue's breakout port only while it has a breakout key. When one of those goes, so does
 * its port, and the cable that was plugged into it is unplugged here, at that moment. Left behind,
 * it would plug itself into whatever later case or option is given the same port name and send
 * those calls to the block the removed one led to, with nobody having wired anything: a call routed
 * somewhere it was never sent, and no error to say so.
 *
 * An output renamed in place keeps its cable. It is the same output under another name, and the
 * block lists its outputs in the order it draws them, so a port in the same place is that one.
 */
export function replaceBlock(flow: Flow, node: FlowNode): Flow {
  const previous = flow.nodes.find((candidate) => candidate.id === node.id);
  if (!previous) return flow;
  const renamed = renamedPorts(previous.block, node.block);
  const outputs = new Set(ports(node.block));
  const wired = new Set<string>();
  let moved = false;
  const edges = flow.edges.flatMap((edge) => {
    if (edge.from !== node.id) return [edge];
    const port = renamed.get(edge.port) ?? edge.port;
    // A port carries one cable, so a rename onto a port that has one leaves that port's own cable.
    if (!outputs.has(port) || wired.has(port)) {
      moved = true;
      return [];
    }
    wired.add(port);
    if (port === edge.port) return [edge];
    moved = true;
    return [{ ...edge, port }];
  });
  return {
    ...flow,
    nodes: flow.nodes.map((candidate) => (candidate.id === node.id ? node : candidate)),
    // The cables as they were when none of them moved, so a change that cannot touch them says so.
    edges: moved ? edges : flow.edges,
  };
}

/**
 * What each port the block had is called now, for the ones that were renamed. Adding or removing a
 * case or an option changes how many outputs there are, and then no port is a rename: the ones that
 * are gone are gone, and their cables with them.
 */
function renamedPorts(before: Block, after: Block): Map<string, string> {
  const renamed = new Map<string, string>();
  const was = ports(before);
  const now = ports(after);
  if (before.type !== after.type || was.length !== now.length) return renamed;
  was.forEach((port, index) => {
    const name = now[index];
    if (name !== undefined && name !== port) renamed.set(port, name);
  });
  return renamed;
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
