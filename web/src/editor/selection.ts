// What is selected on the canvas: one block or one cable, never both. React Flow reports a click on a
// cable as the cable selected and then every block let go of, and Delete takes whatever React Flow
// holds as selected. So both kinds of change are followed here, and the editor draws the blocks and
// cables from the result: a block left marked selected after a cable is clicked is the block Delete
// would take instead of the cable.

import type { EdgeChange, NodeChange } from "@xyflow/react";

export interface CanvasSelection {
  /** The selected block's node id. */
  block: string | null;
  /** The selected cable's id, `${from}:${port}`. */
  cable: string | null;
}

export const NOTHING_SELECTED: CanvasSelection = { block: null, cable: null };

/** The selection after React Flow's changes to the blocks: selecting one lets go of any cable. */
export function afterBlockChanges(selection: CanvasSelection, changes: NodeChange[]): CanvasSelection {
  let next = selection;
  for (const item of changes) {
    if (item.type === "select" && item.selected) next = { block: item.id, cable: null };
    else if ((item.type === "select" || item.type === "remove") && next.block === item.id) next = { ...next, block: null };
  }
  return next;
}

/** The selection after React Flow's changes to the cables: selecting one lets go of any block. */
export function afterCableChanges(selection: CanvasSelection, changes: EdgeChange[]): CanvasSelection {
  let next = selection;
  for (const item of changes) {
    if (item.type === "select" && item.selected) next = { block: null, cable: item.id };
    else if ((item.type === "select" || item.type === "remove") && next.cable === item.id) next = { ...next, cable: null };
  }
  return next;
}
