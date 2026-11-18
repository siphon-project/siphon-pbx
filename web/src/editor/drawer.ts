// The drawer over the inspector, where a block's schedule, queue or prompt is made, or the one it names
// is changed, without leaving the flow: which drawer a block field opens, and how what it made is picked
// in the block it was opened from.

import type { Section } from "../api/types";
import type { Block, Flow } from "../flow/model";
import { replaceBlock } from "./cables";

/** A block field that names a schedule, a queue or a prompt, which the drawer can make one for. */
export type ResourceField = "schedule" | "queue" | "prompt" | "invalid_prompt" | "announcement";

export type ResourceKind = "schedule" | "queue" | "prompt";

/** What the drawer shows: a new one for `field` (`id` null), or the one with `id`. */
export interface OpenedResource {
  field: ResourceField;
  id: string | null;
}

/** What `field` names. */
export function resourceKind(field: ResourceField): ResourceKind {
  switch (field) {
    case "schedule":
    case "queue":
    case "prompt":
      return field;
    case "invalid_prompt":
    case "announcement":
      return "prompt";
  }
}

/** The section a member needs to make or change what `kind` names from inside the editor. The editor is the
 *  flows section's; the drawer writes to the schedule, queue or prompt library, which are not. */
export function sectionOf(kind: ResourceKind): Section {
  switch (kind) {
    case "schedule":
      return "schedules";
    case "queue":
      return "queues";
    case "prompt":
      return "prompts";
  }
}

/** `block` naming `id` in `field`: the block itself when it already does, null when it has no such field. */
function withResource(block: Block, field: ResourceField, id: string): Block | null {
  switch (field) {
    case "schedule":
      if (block.type !== "time_schedule") return null;
      return block.schedule === id ? block : { ...block, schedule: id };
    case "queue":
      if (block.type !== "queue") return null;
      return block.queue === id ? block : { ...block, queue: id };
    case "prompt":
      if (block.type !== "announcement" && block.type !== "ivr_menu") return null;
      return block.prompt === id ? block : { ...block, prompt: id };
    case "invalid_prompt":
      if (block.type !== "ivr_menu") return null;
      return block.invalid_prompt === id ? block : { ...block, invalid_prompt: id };
    case "announcement":
      if (block.type !== "record_call") return null;
      return block.announcement === id ? block : { ...block, announcement: id };
  }
}

/**
 * `flow` with the block of node `nodeId` naming `id` in `field`. The drawer saves after an await, so
 * `flow` is the flow as it is by then. The flow comes back as it was when there is nothing to change:
 * the node was deleted meanwhile, its block has no such field, or it already names `id`.
 */
export function pickResource(flow: Flow, nodeId: string, field: ResourceField, id: string): Flow {
  const node = flow.nodes.find((candidate) => candidate.id === nodeId);
  const block = node ? withResource(node.block, field, id) : null;
  if (!node || !block || block === node.block) return flow;
  // Through replaceBlock, as every block change goes, so no call site has to be read to know that a
  // cable never outlives the port it was plugged into. None of these fields names a port today.
  return replaceBlock(flow, { ...node, block });
}
