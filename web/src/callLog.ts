// How the call log reads a call record: how the call ended, the blocks it passed through, and its
// legs. Kept apart from the page so the reading is tested on its own.

import type { BotReport, CallLeg, CallOutcome, CallRecord, EndedBy, LegOutcome, Outcome, QueueExit, RecordedTraceEntry } from "./api/types";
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
export function outcomeView(outcome: CallOutcome): { label: string; tone: Tone } {
  switch (outcome.outcome) {
    case "answered":
      return { label: "answered", tone: "ok" };
    case "answered_by_bot":
      return { label: "answered by a bot", tone: "ok" };
    case "voicemail_left":
      return { label: "voicemail left", tone: "live" };
    case "no_message_left":
      return { label: "no message left", tone: "idle" };
    case "hung_up":
      return { label: "hung up", tone: "idle" };
    case "rejected":
    case "anonymous_rejected":
      return { label: "rejected", tone: "warn" };
    case "dialled_out":
      return { label: "dialled out", tone: "ok" };
    case "caller_hung_up":
      return { label: "caller hung up", tone: "warn" };
    case "flow_error":
      return { label: "flow error", tone: "crit" };
    case "transferred":
      return { label: "transferred", tone: "ok" };
    case "siprec_recorded":
      return { label: "recorded from another PBX", tone: "ok" };
  }
  return { label: unknownOutcome(outcome), tone: "idle" };
}

/** How a call ended, as a sentence naming the extension or voicemail box. */
export function outcomeSentence(outcome: CallOutcome, directory: Directory): string {
  switch (outcome.outcome) {
    case "answered": {
      const name = directory.extensions.find((extension) => extension.number === outcome.by)?.name;
      return name ? `Answered by ${outcome.by} ${name}.` : `Answered by ${outcome.by}.`;
    }
    case "answered_by_bot":
      return "A voice bot agent of the queue took the call.";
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
    case "anonymous_rejected":
      return `Extension ${outcome.extension} rejects anonymous callers, and the caller withheld their number.`;
    case "dialled_out":
      return `Placed out to ${outcome.number}, and answered.`;
    case "caller_hung_up":
      return "The caller hung up before the flow finished.";
    case "flow_error":
      return `The flow could not continue: ${outcome.message}.`;
    case "transferred":
      return outcome.mode === "refer"
        ? `The voice bot transferred the call to ${outcome.to}, and the caller's side placed it.`
        : outcome.mode === "warm"
          ? `The voice bot asked ${outcome.to} first, who took the call.`
          : `The voice bot transferred the call to ${outcome.to}, and it was answered.`;
    case "siprec_recorded":
      return "Another PBX sent this call to be recorded (SIPREC), and it was recorded.";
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
  /**
   * The flow this block belongs to, when the call was handed to another flow before it: the flow and the
   * version of it that was live at the hand-over. Absent for a block of the flow the call entered, which
   * is also what every record made before a flow could hand a call over looks like.
   */
  flow?: FlowVersionRef;
}

/** One version of one flow, as a trace names it. */
export interface FlowVersionRef {
  id: string;
  version: number;
}

/** The key a flow version is held under once it has been read. */
export function flowVersionKey(flow: FlowVersionRef): string {
  return `${flow.id}@${flow.version}`;
}

export interface CallPath {
  steps: PathStep[];
  /** Every other flow version the call was handed to, once each, in the order it first was: what the page
   *  has to read to name their blocks. Empty for a call that stayed in the flow it entered. */
  flows: FlowVersionRef[];
  /** How the flow says the call ended, and when; null for a trace that stops short of it. */
  finished: { outcome: Outcome; offset_ms: number } | null;
}

/** How a wait in a queue ended, as a line of the step the caller waited in. */
const QUEUE_EXITS: Record<QueueExit, string> = {
  answered: "left the queue: an agent answered",
  abandoned: "left the queue: the caller hung up while waiting",
  failed_over: "left the queue: sent to its failover",
  broke_out: "left the queue: pressed the breakout key",
  ended: "left the queue: the wait ended",
};

/** One transfer a voice bot asked for, as a line of the step it was asked from. */
export function transferNote(entry: {
  to: string;
  mode: string;
  verdict: string;
  reason?: string;
  consult?: { answered: boolean; accepted: boolean };
}): string {
  const verdict = entry.verdict.replaceAll("_", " ");
  const line = `${entry.mode} transfer to ${entry.to}: ${verdict}`;
  const withReason = entry.reason ? `${line} (${entry.reason})` : line;
  if (!entry.consult) return withReason;
  // How the consult went, so a decline the bot heard reads differently from a phone nobody picked up.
  const consult = entry.consult.accepted
    ? "the destination accepted"
    : entry.consult.answered
      ? "the destination answered and did not accept"
      : "the destination never answered";
  return `${withReason}; ${consult}`;
}

/** Milliseconds from one instant to another, never below zero: a clock can read a little behind. */
function between(from: string, to: string): number {
  const milliseconds = Date.parse(to) - Date.parse(from);
  return Number.isFinite(milliseconds) ? Math.max(0, milliseconds) : 0;
}

/** A recorded trace as the blocks the call passed through, in order, timed from the call's start. */
export function callPath(trace: RecordedTraceEntry[], startedAt: string): CallPath {
  const steps: PathStep[] = [];
  const flows: FlowVersionRef[] = [];
  // Where the call is: the flow it entered until a line says it was handed on. Every line after a hand-over
  // belongs to the flow it names, and the same node id in two flows is two different blocks.
  let current: FlowVersionRef | undefined;
  let finished: CallPath["finished"] = null;
  // The step a line belongs to: the current one when it names the same block or none, else a new one.
  const stepFor = (node: string | null, at: number): PathStep => {
    const last = steps[steps.length - 1];
    if (last && (node === null || last.node === node)) return last;
    const step: PathStep = { node, block: null, offset_ms: at, left: null, connected: null, notes: [] };
    if (current) step.flow = current;
    steps.push(step);
    return step;
  };
  for (const entry of trace) {
    const at = between(startedAt, entry.at);
    const node = entry.node ?? null;
    switch (entry.step) {
      case "entered": {
        const step: PathStep = { node, block: entry.block, offset_ms: at, left: null, connected: null, notes: [] };
        if (current) step.flow = current;
        steps.push(step);
        break;
      }
      case "entered_flow":
        current = { id: entry.flow, version: entry.version };
        if (!flows.some((known) => flowVersionKey(known) === flowVersionKey(current as FlowVersionRef))) flows.push(current);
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
      case "connected_to_bot":
        stepFor(node, at).notes.push({ text: "connected to a voice bot agent", offset_ms: at });
        break;
      case "joined_queue":
        stepFor(node, at).notes.push({ text: `joined the queue ${entry.name ?? entry.queue}`, offset_ms: at });
        break;
      case "left_queue":
        stepFor(node, at).notes.push({ text: QUEUE_EXITS[entry.result], offset_ms: at });
        break;
      case "transfer":
        stepFor(node, at).notes.push({ text: transferNote(entry), offset_ms: at });
        break;
      case "finished":
        finished = { outcome: entry.outcome, offset_ms: at };
        break;
    }
  }
  return { steps, flows, finished };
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

/** One SIP leg of a call: the one it arrived on, or one it placed. */
export interface Leg {
  /** Counted from 1, in the order the legs began. */
  number: number;
  direction: "inbound" | "outbound";
  sip_call_id: string;
  /** Who this leg reached, in as few words as the record allows. Null for the leg the call arrived on. */
  who: string | null;
  /** What became of it, and the response it ended on. Both null for the leg the call arrived on. */
  outcome: LegOutcome | null;
  code: number | null;
}

/**
 * The legs of a call, the one it arrived on first.
 *
 * The caller's leg is the call's own Call-ID; each leg the call placed is its own SIP dialog under a
 * Call-ID siphon-sip generated, which is the only way back to that leg's captured traffic.
 *
 * A call this PBX placed (`origin` `api`) arrived on nothing: its own Call-ID is the first leg it placed,
 * which the record lists with the others, so no inbound leg is shown and no Call-ID appears twice.
 */
export function callLegs(call: CallRecord): Leg[] {
  const legs: Leg[] =
    call.origin === "api"
      ? []
      : [{ number: 1, direction: "inbound", sip_call_id: call.sip_call_id, who: null, outcome: null, code: null }];
  for (const leg of call.legs) {
    legs.push({
      number: legs.length + 1,
      direction: "outbound",
      sip_call_id: leg.sip_call_id,
      who: legWho(leg),
      outcome: leg.outcome,
      code: leg.code,
    });
  }
  return legs;
}

/**
 * Who a leg reached. An extension of ours is named by its number; anything else by the user part of what
 * was rung, which for a carrier is the number dialled.
 */
function legWho(leg: CallLeg): string {
  if (leg.extension_number) {
    return `extension ${leg.extension_number}`;
  }
  const user = (leg.aor ?? leg.target).replace(/^sips?:/, "").split("@")[0];
  return user || leg.target;
}

/** What a leg's outcome says happened to it, in the words an operator reads. */
export function legOutcome(outcome: LegOutcome): string {
  switch (outcome) {
    case "ringing":
      return "still ringing when the call ended";
    case "answered":
      return "answered";
    case "rejected":
      return "refused by the far end";
    case "timeout":
      return "rang out";
    case "cancelled":
      return "cancelled";
    case "unsent":
      return "never reached the network";
    default:
      return "ended";
  }
}

/** How long a call lasted, in milliseconds. */
export function callLength(call: CallRecord): number {
  return between(call.started_at, call.ended_at);
}

/** Whether the call is one the member reading it missed: it rang one of their phones and none of them took
 *  it. Only ever true in a member's own log; an administrator's says nothing about who missed what. */
export function missedByThem(call: CallRecord): boolean {
  return call.missed === true;
}

/** What a recording session another PBX sent (SIPREC) is called when its metadata named nobody with a number. */
export const RECORDED_ELSEWHERE = "recorded by another PBX";

/** What a recording session another PBX sent is called when nobody in its metadata has a number: where it came
 *  from when the address was kept, otherwise only that it was recorded elsewhere. */
export function recordedBy(source: string | null): string {
  return source ? `recorded by ${source}` : RECORDED_ELSEWHERE;
}

/** `from → to`, or `from` alone when nothing was dialled: an arrow pointing at nothing says nothing. */
export function callLine(from: string, to: string): string {
  return to ? `${from} → ${to}` : from;
}

/** Who placed the call: the API token that asked for it, one of the organisation's own extensions when its
 *  phone did, otherwise the number it came from. A call placed through the API from an extension names both,
 *  since the person did not dial it. */
export function placedBy(call: CallRecord): string {
  if (call.origin === "siprec") return call.caller_number || recordedBy(call.siprec_source);
  if (call.origin === "api") {
    const token = `API token ${call.api_token?.name ?? "(unknown)"}`;
    return call.caller_extension ? `${token}, from extension ${call.caller_extension}` : token;
  }
  if (call.caller_extension) return `extension ${call.caller_extension}`;
  return call.caller_number || "unknown";
}

/** Who ended a call, in the words an operator reads. */
export function endedByWords(endedBy: EndedBy): string {
  switch (endedBy) {
    case "caller":
      return "the caller";
    case "bridged_party":
      return "the person the caller was connected to";
    case "bot":
      return "the voice bot";
    case "flow":
      return "the PBX";
    case "transfer":
      return "a transfer";
    default:
      return "unknown";
  }
}

/** What a voice bot reported, in a sentence. A bot the call left without a report said nothing. */
export function botReportWords(report: BotReport | null): string {
  if (!report) return "reported nothing";
  switch (report.kind) {
    case "chose":
      return `chose ${report.option}`;
    case "finished":
      return "finished the conversation";
    case "failed":
      return `failed: ${report.reason}`;
    case "transferred":
      return `transferred the caller to ${report.to} (${report.mode})`;
    default:
      return "reported something this version does not know";
  }
}

/** One line of the facts a call keeps beyond what it was. */
export interface CallFact {
  label: string;
  value: string;
}

/** What siphon-sip's reason words mean, in a sentence's first word. A word not listed is shown with its underscores as spaces. */
const HANGUP_REASON_WORDS: Record<string, string> = {
  bye: "Hung up",
  cancelled: "Cancelled",
  rejected: "Rejected",
  failed: "Failed",
  media_failed: "Media failed",
  transfer_failed: "Transfer failed",
  terminated: "Ended by the PBX",
};

/** The reason phrases of the SIP codes a call most often ends with (RFC 3261 section 21), so a code reads as more than a number. */
const SIP_REASON_PHRASES: Record<number, string> = {
  403: "Forbidden",
  404: "Not Found",
  408: "Request Timeout",
  410: "Gone",
  480: "Temporarily Unavailable",
  484: "Address Incomplete",
  486: "Busy Here",
  487: "Request Terminated",
  488: "Not Acceptable Here",
  500: "Server Internal Error",
  502: "Bad Gateway",
  503: "Service Unavailable",
  504: "Server Time-out",
  600: "Busy Everywhere",
  603: "Decline",
  604: "Does Not Exist Anywhere",
};

/**
 * Why a call ended, in words: the reason first, then the SIP status it ended with, if any. A call that ended with
 * a BYE carries no status, so it reads "Hung up (BYE)" rather than a missing code. `null` when the call kept
 * neither, so the row is left out rather than shown empty.
 */
export function hangupCauseWords(sipCode: number | null, reason: string | null): string | null {
  const status = sipCode === null ? null : [String(sipCode), SIP_REASON_PHRASES[sipCode]].filter(Boolean).join(" ");
  if (!reason) return status;
  const words = HANGUP_REASON_WORDS[reason] ?? reason.replace(/_/g, " ").replace(/^./, (first) => first.toUpperCase());
  if (status !== null) return `${words} (${status})`;
  return reason === "bye" ? `${words} (BYE)` : words;
}

/**
 * The facts a call kept for a recording's receiver, as rows for the call detail. A fact the record does not
 * have is left out rather than shown as a value: a call recorded before they were kept reads as having none,
 * which is not the same as a caller who did not withhold their number.
 */
export function callFacts(call: CallRecord): CallFact[] {
  const facts: CallFact[] = [];
  if (call.direction) facts.push({ label: "Direction", value: call.direction });
  if (call.caller_withheld !== null) facts.push({ label: "Caller ID", value: call.caller_withheld ? "withheld" : "shown" });
  if (call.trunk_name && call.origin === "sip") facts.push({ label: "Came in on", value: call.trunk_name });
  if (call.answered_at) {
    const after = between(call.started_at, call.answered_at);
    facts.push({ label: "Answered", value: `after ${duration(after)}` });
  }
  if (call.ended_by) facts.push({ label: "Ended by", value: endedByWords(call.ended_by) });
  const cause = hangupCauseWords(call.hangup_sip_code, call.hangup_reason);
  if (cause !== null) facts.push({ label: "Hangup cause", value: cause });
  for (const bot of call.voice_bots ?? []) {
    facts.push({ label: "Voice bot", value: `${bot.name ?? "a bot that is gone"} ${botReportWords(bot.report)}` });
  }
  if (call.translated_secs !== undefined) {
    const length = duration(call.translated_secs * 1000);
    facts.push({
      label: "Translated",
      value: call.translation_end_reason ? `for ${length}, ended: ${call.translation_end_reason}` : `for ${length}`,
    });
  }
  if (call.origin === "siprec" && call.siprec_source) facts.push({ label: "Recorded by", value: call.siprec_source });
  if (call.origin === "siprec" && call.siprec_selected_by) {
    facts.push({ label: "Selected by number", value: call.siprec_selected_by });
  }
  for (const participant of call.siprec?.participants ?? []) {
    const value =
      participant.name && participant.aor ? `${participant.name} (${participant.aor})` : participant.name || participant.aor;
    if (value) facts.push({ label: "Participant", value });
  }
  return facts;
}
