// An organisation's transfer destinations, as the pages show them: where its voice bot may hand a caller on.
//
// The server checks every destination against the organisation's own extensions and queues and refuses what
// does not hold up, so nothing here is a gate. What this adds is the wording: what a target is in words, what
// each mode does, and which destinations a voice block narrows its bot to.

import { ApiError } from "./api/client";
import type { Extension, QueueRecord, TransferDestination, TransferMode, TransferTarget } from "./api/types";

/** Every mode, in the order the server keeps them, with what each does in a sentence. */
export const MODES: { mode: TransferMode; label: string; means: string }[] = [
  { mode: "cold", label: "Cold", means: "The PBX rings the destination and joins the caller when it answers." },
  {
    mode: "warm",
    label: "Warm",
    means: "The bot speaks to the destination first; the caller is joined only if it accepts.",
  },
  { mode: "refer", label: "Refer", means: "The caller's own side is asked to place the call (a SIP REFER)." },
];

/** Which kind of target, for a picker. */
export type TargetKind = "extension" | "number" | "ring_group" | "queue";

export const TARGET_KINDS: { kind: TargetKind; label: string }[] = [
  { kind: "extension", label: "An extension" },
  { kind: "ring_group", label: "Several extensions" },
  { kind: "queue", label: "A queue" },
  { kind: "number", label: "A number outside" },
];

export function kindOf(target: TransferTarget): TargetKind {
  if ("extension" in target) return "extension";
  if ("number" in target) return "number";
  if ("ring_group" in target) return "ring_group";
  return "queue";
}

/** An empty target of `kind`, for when the picker changes. */
export function emptyTarget(kind: TargetKind): TransferTarget {
  switch (kind) {
    case "extension":
      return { extension: "" };
    case "number":
      return { number: "" };
    case "ring_group":
      return { ring_group: [] };
    case "queue":
      return { queue: "" };
  }
}

/** A destination with nothing filled in yet. */
export function blankDestination(): TransferDestination {
  return { name: "", description: "", target: { extension: "" }, modes: ["cold"] };
}

/** Where a destination leads, in words, by the names the organisation gave its extensions and queues. */
export function describeTarget(target: TransferTarget, extensions: Extension[], queues: QueueRecord[]): string {
  const extension = (number: string) => {
    const found = extensions.find((candidate) => candidate.number === number);
    return found ? `${number} (${found.name})` : number;
  };
  if ("extension" in target) return `Extension ${extension(target.extension)}`;
  if ("number" in target) return `The number ${target.number}`;
  if ("ring_group" in target) return `Extensions ${target.ring_group.map(extension).join(", ")}, together`;
  const queue = queues.find((candidate) => candidate.id === target.queue);
  return `Queue ${queue ? queue.name : target.queue}`;
}

/** The modes, in words. */
export function describeModes(modes: TransferMode[]): string {
  return MODES.filter((entry) => modes.includes(entry.mode))
    .map((entry) => entry.label.toLowerCase())
    .join(", ");
}

/** `modes` with `mode` on or off, kept in the server's order. */
export function withMode(modes: TransferMode[], mode: TransferMode, on: boolean): TransferMode[] {
  return MODES.map((entry) => entry.mode).filter((candidate) =>
    candidate === mode ? on : modes.includes(candidate),
  );
}

/** Whether an error is the server refusing any number because the operator forbids it. */
export function anyNumberRefused(error: unknown): boolean {
  return error instanceof ApiError && error.code === "any_number_not_allowed";
}

/** A voice block's subset with `name` on or off. Absent stays absent until a name is turned off, which is the
 *  moment the block starts naming only some; turning the last one back on leaves the explicit full list. */
export function withSubset(
  subset: string[] | undefined,
  name: string,
  on: boolean,
  all: string[],
): string[] {
  const current = subset ?? all;
  return all.filter((candidate) => (candidate === name ? on : current.includes(candidate)));
}

/** What a voice block's subset means, in one sentence. */
export function describeSubset(subset: string[] | undefined, all: string[]): string {
  if (all.length === 0) return "This organisation has no transfer destinations, so the bot is told none.";
  if (subset === undefined) return "The bot is told every one of the organisation's transfer destinations.";
  if (subset.length === 0) return "The bot is told none of the organisation's transfer destinations.";
  return `The bot is told ${subset.length === 1 ? "one" : subset.length} of the organisation's ${all.length} transfer destinations.`;
}
