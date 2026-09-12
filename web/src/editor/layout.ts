// Tidy up: lay the graph out in columns, each block one step further from the entry than the block
// that leads to it, and rows in the order its ports are drawn. Cycles (a menu that loops back) keep
// the column they were first given.

import type { Flow, FlowNode } from "../flow/model";
import { ports } from "../flow/model";

export const COLUMN_WIDTH = 208;
export const ROW_HEIGHT = 168;
export const ORIGIN = { x: 40, y: 40 };

/** The same flow with every node placed. */
export function tidy(flow: Flow): Flow {
  const byId = new Map(flow.nodes.map((node) => [node.id, node]));
  const column = new Map<string, number>();
  const order: string[] = [];
  const entries = flow.nodes.filter((node) => node.block.type === "inbound");
  const roots = entries.length ? entries : flow.nodes.slice(0, 1);

  const queue: { id: string; depth: number }[] = roots.map((node) => ({ id: node.id, depth: 0 }));
  while (queue.length) {
    const step = queue.shift();
    if (!step) break;
    const node = byId.get(step.id);
    if (!node || column.has(step.id)) continue;
    column.set(step.id, step.depth);
    order.push(step.id);
    for (const port of ports(node.block)) {
      const edge = flow.edges.find((candidate) => candidate.from === step.id && candidate.port === port);
      if (edge && byId.has(edge.to) && !column.has(edge.to)) queue.push({ id: edge.to, depth: step.depth + 1 });
    }
  }
  // Anything unreachable goes in a column of its own, to the right.
  const deepest = Math.max(0, ...column.values());
  for (const node of flow.nodes) {
    if (!column.has(node.id)) {
      column.set(node.id, deepest + 1);
      order.push(node.id);
    }
  }

  const rows = new Map<number, number>();
  const placed = new Map<string, { x: number; y: number }>();
  for (const id of order) {
    const at = column.get(id) ?? 0;
    const row = rows.get(at) ?? 0;
    rows.set(at, row + 1);
    placed.set(id, { x: ORIGIN.x + at * COLUMN_WIDTH, y: ORIGIN.y + row * ROW_HEIGHT });
  }

  return {
    ...flow,
    nodes: flow.nodes.map((node: FlowNode) => ({ ...node, position: placed.get(node.id) ?? node.position })),
  };
}
