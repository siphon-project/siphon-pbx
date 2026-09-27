// How the call log reads a call record: how the call ended, the blocks it passed through, and its
// legs. Kept apart from the page so the reading is tested on its own.

import type { CallRecord, Outcome, RecordedTraceEntry } from "./api/types";
import type { IconName } from "./components/Icon";
import type { Directory } from "./directory";
import { nodeSummary } from "./editor/summary";
import { CATALOGUE, type Family } from "./flow/catalogue";
import { type Flow, portLabel, REJECT_CAUSE_LABELS } from "./flow/model";
import { duration } from "./format";

export type Tone = "ok" | "live" | "idle" | "warn" | "crit";

/** The name of an outcome this UI does not know, such as one a later release records. */
function unknownOutcome(outcome: unknown): string {
  const name = (outcome as { outcome?: unknown } | null)?.outcome;
  return typeof name === "string" ? name.replaceAll("_", " ") : "unknown";
}

/** How a call ended, in the words and tone of its pill. */
export function outcomeView(outcome: Outcome): { label: string; tone: Tone } {
  switch (outcome.outcome) {
    case "answered":
      return { label: "answered", tone: "ok" };
    case "voicemail_left":
      return { label: "voicemail left", tone: "live" };
    case "no_message_left":
      return { label: "no message left", tone: "idle" };
    case "hung_up":
      return { label: "hung up", tone: "idle" };
    case "rejected":
      return { label: "rejected", tone: "warn" };
    case "dialled_out":
      return { label: "dialled out", tone: "ok" };
    case "caller_hung_up":
      return { label: "caller hung up", tone: "warn" };
    case "flow_error":
      return { label: "flow error", tone: "crit" };
  }
  return { label: unknownOutcome(outcome), tone: "idle" };
}

/** How a call ended, as a sentence naming the extension or voicemail box. */
export function outcomeSentence(outcome: Outcome, directory: Directory): string {
  switch (outcome.outcome) {
    case "answered": {
      const name = directory.extensions.find((extension) => extension.number === outcome.by)?.name;
      return name ? `Answered by ${outcome.by} ${name}.` : `Answered by ${outcome.by}.`;
    }
    case "voicemail_left": {
      const mailbox = directory.mailboxes.find((candidate) => candidate.id === outcome.mailbox)?.name;
      return `Left a ${duration(outcome.duration_ms)} message in ${mailbox ?? "a voicemail box"}.`;
    }
    case "no_message_left": {
      const mailbox = directory.mailboxes.find((candidate) => candidate.id === outcome.mailbox)?.name;
      return `Reached ${mailbox ?? "a voicemail box"} and left no message.`;
    }
    case "hung_up":
      return "The flow hung up.";
    case "rejected":
      return `The flow refused the call: ${REJECT_CAUSE_LABELS[outcome.cause].toLowerCase()}.`;
    case "dialled_out":
      return `Placed out to ${outcome.number}, and answered.`;
    case "caller_hung_up":
      return "The caller hung up before the flow finished.";
    case "flow_error":
      return `The flow could not continue: ${outcome.message}.`;
  }
  return `The call ended: ${unknownOutcome(outcome)}.`;
}

/** One block the call passed through. A block entered twice is two steps. */
export interface PathStep {
  /** The block's node id in the flow version the call entered. */
  node: string | null;
  /** The kind of block as the trace names it, such as `ring_extension`; null when the trace did not say. */
  block: string | null;
  /** When the call entered the block, in milliseconds after the call started. */
  offset_ms: number;
  /** The port the call left by and why; null when the call went no further from here. */
  left: { port: string; reason: string; offset_ms: number } | null;
  /** The extension the call was put through to here. */
  connected: { extension: string; offset_ms: number } | null;
  notes: { text: string; offset_ms: number }[];
}

export interface CallPath {
  steps: PathStep[];
  /** How the flow says the call ended, and when; null for a trace that stops short of it. */
  finished: { outcome: Outcome; offset_ms: number } | null;
}

/** Milliseconds from one instant to another, never below zero: a clock can read a little behind. */
function between(from: string, to: string): number {
  const milliseconds = Date.parse(to) - Date.parse(from);
  return Number.isFinite(milliseconds) ? Math.max(0, milliseconds) : 0;
}

/** A recorded trace as the blocks the call passed through, in order, timed from the call's start. */
export function callPath(trace: RecordedTraceEntry[], startedAt: string): CallPath {
  const steps: PathStep[] = [];
  let finished: CallPath["finished"] = null;
  // The step a line belongs to: the current one when it names the same block or none, else a new one.
  const stepFor = (node: string | null, at: number): PathStep => {
    const last = steps[steps.length - 1];
    if (last && (node === null || last.node === node)) return last;
    const step: PathStep = { node, block: null, offset_ms: at, left: null, connected: null, notes: [] };
    steps.push(step);
    return step;
  };
  for (const entry of trace) {
    const at = between(startedAt, entry.at);
    const node = entry.node ?? null;
    switch (entry.step) {
      case "entered":
        steps.push({ node, block: entry.block, offset_ms: at, left: null, connected: null, notes: [] });
        break;
      case "left":
        stepFor(node, at).left = { port: entry.port, reason: entry.reason, offset_ms: at };
        break;
      case "note":
        stepFor(node, at).notes.push({ text: entry.text, offset_ms: at });
        break;
      case "connected":
        stepFor(node, at).connected = { extension: entry.extension, offset_ms: at };
        break;
      case "finished":
        finished = { outcome: entry.outcome, offset_ms: at };
        break;
    }
  }
  return { steps, finished };
}

export interface StepLabel {
  title: string;
  kind: string;
  family: Family;
  icon: IconName;
  /** The port the call left by, as the canvas names it. */
  leftBy: string | null;
}

/**
 * What a step shows. With the flow version the call entered, the block's own name and kind, as on the
 * canvas; without it (the flow was deleted, or the version could not be read), the node id and the
 * kind the trace wrote down.
 */
export function stepLabel(step: PathStep, flow: Flow | null, directory: Directory): StepLabel {
  const node = flow?.nodes.find((candidate) => candidate.id === step.node);
  if (node) {
    const summary = nodeSummary(node, directory);
    return {
      title: summary.title,
      kind: summary.kind,
      family: summary.family,
      icon: summary.icon,
      leftBy: step.left ? portLabel(node.block, step.left.port) : null,
    };
  }
  const info = CATALOGUE.find((entry) => entry.type === step.block);
  return {
    title: step.node ?? "no block",
    kind: info?.name ?? step.block ?? "",
    family: info?.family ?? "end",
    icon: info?.icon ?? "flows",
    leftBy: step.left ? step.left.port.replaceAll("_", " ") : null,
  };
}

/** One SIP leg of a call. */
export interface Leg {
  /** Counted from 1, in the order the legs began. */
  number: number;
  direction: "inbound";
  sip_call_id: string;
}

/**
 * The legs of a call. A record names the caller's leg by its Call-ID and no other: siphon-sip 1.8.7
 * cannot place an outbound leg, so no call has a second one yet.
 */
export function callLegs(call: CallRecord): Leg[] {
  return [{ number: 1, direction: "inbound", sip_call_id: call.sip_call_id }];
}

/** How long a call lasted, in milliseconds. */
export function callLength(call: CallRecord): number {
  return between(call.started_at, call.ended_at);
}
