// What the call detail record pages decide without asking the server: how a record reads, how pages of
// them are pulled and merged, the CSV a list is exported as, and how the delivery list reads.
//
// The records are the frozen ones the API pulls by cursor. The API orders them by when they became visible
// (oldest first, which is what a poller needs); the console asks for `newest` and appends older pages below,
// so the list is the newest frozen records first and "Show older records" walks backwards.

import type {
  Cdr,
  CdrDelivery,
  CdrDeliveryState,
  CdrDirection,
  CdrDisposition,
  CdrHandlerKind,
  CdrHangupBy,
  CdrLeg,
  CdrOrder,
  CdrPage,
  CdrReceiver,
  CdrResendFrom,
} from "./api/types";
import type { Tone } from "./callLog";
import { duration } from "./format";

// ── how a record reads ──────────────────────────────────────────────────────────────────────────────

/** A disposition in words and tone. Answered is emerald, no answer and busy are amber, failed is red and a
 *  call the caller cancelled is muted: none of them is the orange accent (`live`), which is the primary action
 *  and the call's path, so a status is never mistaken for either. */
export function dispositionView(disposition: CdrDisposition): { label: string; tone: Tone } {
  switch (disposition) {
    case "answered":
      return { label: "Answered", tone: "ok" };
    case "no_answer":
      return { label: "No answer", tone: "warn" };
    case "busy":
      return { label: "Busy", tone: "warn" };
    case "failed":
      return { label: "Failed", tone: "crit" };
    case "cancelled":
      return { label: "Cancelled", tone: "idle" };
  }
  // A disposition a later release adds: shown as it is named, muted.
  return { label: String(disposition).replaceAll("_", " "), tone: "idle" };
}

/** Which way a call went; a recording session another PBX sent has no direction. */
export function directionLabel(direction: CdrDirection): string {
  switch (direction) {
    case "inbound":
      return "Inbound";
    case "outbound":
      return "Outbound";
    case "internal":
      return "Internal";
    default:
      return "Unknown";
  }
}

const HANDLERS: Record<CdrHandlerKind, string> = {
  voice_bot: "Voice bot",
  extension: "Extension",
  ring_group: "Ring group",
  queue: "Queue",
  voicemail: "Voicemail",
  external: "External number",
  flow: "Flow",
};

/** Who handled the call: `Extension 101 Alex Morgan`, `Queue Sales`, or just the kind. */
export function handledByLabel(handled: Cdr["handled_by"]): string {
  const kind = HANDLERS[handled.kind] ?? String(handled.kind).replaceAll("_", " ");
  const detail = [handled.id, handled.name].filter((part): part is string => !!part && part !== "").join(" ");
  return detail ? `${kind} ${detail}` : kind;
}

/** Who hung up, in words. */
export function hangupByLabel(by: CdrHangupBy): string {
  switch (by) {
    case "caller":
      return "The caller";
    case "bridged_party":
      return "The party the caller was connected to";
    case "bot":
      return "The voice bot";
    case "flow":
      return "The PBX (the flow ended it)";
    case "transfer":
      return "A transfer";
    default:
      return "Not known";
  }
}

/** How a leg reads: `ring 201 (cancelled, 487)`. */
export function legLabel(leg: CdrLeg): string {
  const code = leg.sip_code === null ? "" : `, ${leg.sip_code}`;
  return `${leg.kind} ${leg.to} (${dispositionView(leg.disposition).label.toLowerCase()}${code})`;
}

/** A length for the list, as the call log writes one: `30 s`, `3:00`. */
export function lengthLabel(milliseconds: number): string {
  return duration(milliseconds);
}

/** The call log's page for a record's call, which opens it by its Call-ID and its own id. */
export function callLogLink(cdr: Pick<Cdr, "sip_call_id" | "call_id">): string {
  return `/calls?${new URLSearchParams({ call_id: cdr.sip_call_id, open: cdr.call_id }).toString()}`;
}

/** Whether the call a record is of is still in the call log: retention deletes call rows, a record outlives
 *  them. `calls` is what the call log answered for the record's Call-ID. */
export function callStillExists(calls: { id: string }[], cdr: Pick<Cdr, "call_id">): boolean {
  return calls.some((call) => call.id === cdr.call_id);
}

// ── pulling pages ───────────────────────────────────────────────────────────────────────────────────

/** The query string of a pull: only what is given. The cursor is passed back exactly as it was handed out. */
export function cdrQuery(options: {
  cursor?: string | null;
  limit?: number;
  order?: CdrOrder;
  organisation?: string;
}): string {
  const query = new URLSearchParams();
  if (options.order) query.set("order", options.order);
  if (options.limit !== undefined) query.set("limit", String(options.limit));
  if (options.cursor) query.set("cursor", options.cursor);
  if (options.organisation) query.set("organisation", options.organisation);
  const text = query.toString();
  return text === "" ? "" : `?${text}`;
}

/** What a pull holds: the records read so far, where the next page starts, and whether the last page stopped
 *  at its limit with records behind it. */
export interface Pulled {
  records: Cdr[];
  cursor: string | null;
  more: boolean;
}

/** How many pages one pull reads at most, so asking for "everything back to a date" cannot run unbounded. */
export const MAX_PAGES = 50;

/**
 * Read pages with `fetchPage` until the API says there is no more (`more` false), `stopWhen` is satisfied by
 * what has been read, or `maxPages` pages have been read. The cursor each page gives is passed back unchanged
 * to the next, and an empty page's echo of the cursor it was sent keeps it. A pull that stops early leaves
 * `more` true, so the caller can offer to carry on from `cursor`.
 */
export async function pullPages(
  fetchPage: (cursor: string | null) => Promise<CdrPage>,
  options: { cursor?: string | null; maxPages?: number; stopWhen?: (records: Cdr[]) => boolean } = {},
): Promise<Pulled> {
  const maxPages = options.maxPages ?? MAX_PAGES;
  const records: Cdr[] = [];
  let cursor = options.cursor ?? null;
  let more = true;
  for (let pages = 0; pages < maxPages && more; pages += 1) {
    const page = await fetchPage(cursor);
    records.push(...page.cdrs);
    cursor = page.next_cursor ?? cursor;
    more = page.more;
    if (options.stopWhen?.(records)) break;
  }
  return { records, cursor, more };
}

/** `older` appended to `shown`, without a record twice (a refresh can overlap a page already held). */
export function appendOlder(shown: Cdr[], older: Cdr[]): Cdr[] {
  const held = new Set(shown.map((cdr) => cdr.cdr_id));
  return [...shown, ...older.filter((cdr) => !held.has(cdr.cdr_id))];
}

// ── narrowing what is loaded ────────────────────────────────────────────────────────────────────────

/** A narrowing of the records already loaded: the API has no filters, so this is never a search of all of
 *  them, and the page says so. Dates are `YYYY-MM-DD` in the browser's zone, or "" for none. */
export interface Narrowing {
  from: string;
  to: string;
  disposition: CdrDisposition | "";
  direction: CdrDirection | "";
}

export const NO_NARROWING: Narrowing = { from: "", to: "", disposition: "", direction: "" };

/** The start of the local day `date` (`YYYY-MM-DD`) in milliseconds, or null for none or nonsense. */
function startOfDay(date: string): number | null {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(date)) return null;
  const parsed = new Date(`${date}T00:00:00`).getTime();
  return Number.isNaN(parsed) ? null : parsed;
}

/** Whether `narrowing` leaves anything out. */
export function isNarrowed(narrowing: Narrowing): boolean {
  return (
    startOfDay(narrowing.from) !== null ||
    startOfDay(narrowing.to) !== null ||
    narrowing.disposition !== "" ||
    narrowing.direction !== ""
  );
}

/** The records of `records` that start inside `narrowing`: from the first moment of `from` to the last of `to`. */
export function narrow(records: Cdr[], narrowing: Narrowing): Cdr[] {
  const from = startOfDay(narrowing.from);
  const toStart = startOfDay(narrowing.to);
  const to = toStart === null ? null : toStart + 86_400_000;
  return records.filter((cdr) => {
    const started = Date.parse(cdr.started_at);
    if (from !== null && started < from) return false;
    if (to !== null && started >= to) return false;
    if (narrowing.disposition !== "" && cdr.disposition !== narrowing.disposition) return false;
    if (narrowing.direction !== "" && cdr.direction !== narrowing.direction) return false;
    return true;
  });
}

/** Whether what has been read already reaches back past the start of `from`, so no older page can hold a
 *  record inside the range. `from` empty is never reached. */
export function reachesBack(records: Cdr[], from: string): boolean {
  const start = startOfDay(from);
  if (start === null || records.length === 0) return false;
  const oldest = Math.min(...records.map((cdr) => Date.parse(cdr.started_at)));
  return oldest < start;
}

// ── CSV ─────────────────────────────────────────────────────────────────────────────────────────────

/** One column of the export: its heading, which is the name documented in docs/call-detail-records.md, and
 *  what it reads from a record. */
export interface CsvColumn {
  heading: string;
  value: (cdr: Cdr) => string | number | boolean | null;
}

/** The export's columns, in order. Times are RFC 3339 in UTC and durations are milliseconds, exactly as the
 *  record has them; nothing is formatted for a person, so a spreadsheet or a script reads the same values the
 *  webhook delivers. The legs and the recordings are counted, not unrolled: a record is one row. */
export const CSV_COLUMNS: CsvColumn[] = [
  { heading: "cdr_id", value: (cdr) => cdr.cdr_id },
  { heading: "call_id", value: (cdr) => cdr.call_id },
  { heading: "linked_call_id", value: (cdr) => cdr.linked_call_id },
  { heading: "sip_call_id", value: (cdr) => cdr.sip_call_id },
  { heading: "organisation_id", value: (cdr) => cdr.organisation.id },
  { heading: "organisation_external_ref", value: (cdr) => cdr.organisation.external_ref },
  { heading: "organisation_name", value: (cdr) => cdr.organisation.name },
  { heading: "direction", value: (cdr) => cdr.direction },
  { heading: "dialled_number", value: (cdr) => cdr.dialled_number },
  { heading: "caller_number", value: (cdr) => cdr.caller.number },
  { heading: "caller_name", value: (cdr) => cdr.caller.name },
  { heading: "caller_withheld", value: (cdr) => cdr.caller.withheld },
  { heading: "caller_extension", value: (cdr) => cdr.caller.extension },
  { heading: "callee_number", value: (cdr) => cdr.callee.number },
  { heading: "callee_extension", value: (cdr) => cdr.callee.extension },
  { heading: "trunk_id", value: (cdr) => cdr.trunk?.id ?? null },
  { heading: "trunk_name", value: (cdr) => cdr.trunk?.name ?? null },
  { heading: "started_at", value: (cdr) => cdr.started_at },
  { heading: "answered_at", value: (cdr) => cdr.answered_at },
  { heading: "ended_at", value: (cdr) => cdr.ended_at },
  { heading: "duration_ms", value: (cdr) => cdr.duration_ms },
  { heading: "billable_ms", value: (cdr) => cdr.billable_ms },
  { heading: "disposition", value: (cdr) => cdr.disposition },
  { heading: "hangup_by", value: (cdr) => cdr.hangup.by },
  { heading: "hangup_sip_code", value: (cdr) => cdr.hangup.sip_code },
  { heading: "hangup_reason", value: (cdr) => cdr.hangup.reason },
  { heading: "handled_by_kind", value: (cdr) => cdr.handled_by.kind },
  { heading: "handled_by_id", value: (cdr) => cdr.handled_by.id },
  { heading: "handled_by_name", value: (cdr) => cdr.handled_by.name },
  { heading: "leg_count", value: (cdr) => cdr.legs.length },
  { heading: "recording_count", value: (cdr) => cdr.recordings.length },
  { heading: "node", value: (cdr) => cdr.node },
];

/** A dial string: digits with an optional leading plus, and the pad characters. It is a number, not a formula,
 *  even though it may start with `+`. */
const DIAL_STRING = /^\+?[0-9*#]+$/;

/** One cell, quoted as RFC 4180 asks: wrapped in double quotes when it holds a comma, a double quote or a line
 *  break, with a double quote inside doubled. A value a spreadsheet would run as a formula (it starts with
 *  `=`, `+`, `-`, `@`, a tab or a carriage return, and is not a plain dial string) is given a leading
 *  apostrophe first, because a caller's name or number is whatever the far end sent. */
export function csvCell(value: string | number | boolean | null): string {
  if (value === null) return "";
  let text = String(value);
  if (typeof value === "string" && /^[=+\-@\t\r]/.test(text) && !DIAL_STRING.test(text)) text = `'${text}`;
  return /[",\r\n]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

/** The records as CSV: a heading row and a row per record, every line ended with CRLF as RFC 4180 has it. */
export function cdrsToCsv(records: Cdr[]): string {
  const lines = [CSV_COLUMNS.map((column) => column.heading).join(",")];
  for (const cdr of records) lines.push(CSV_COLUMNS.map((column) => csvCell(column.value(cdr))).join(","));
  return `${lines.join("\r\n")}\r\n`;
}

/** The file an export is saved as: `call-records-2026-12-01.csv`, from the day it was made. */
export function csvFileName(now: Date = new Date()): string {
  return `call-records-${now.toISOString().slice(0, 10)}.csv`;
}

/** Save `text` as `name` through the browser. The byte order mark lets a spreadsheet read it as UTF-8. */
export function downloadCsv(name: string, text: string): void {
  const blob = new Blob(["﻿", text], { type: "text/csv;charset=utf-8" });
  const link = document.createElement("a");
  link.href = URL.createObjectURL(blob);
  link.download = name;
  link.click();
  URL.revokeObjectURL(link.href);
}

// ── deliveries ──────────────────────────────────────────────────────────────────────────────────────

/** A delivery's state in words. */
export function deliveryStateLabel(state: CdrDeliveryState): string {
  switch (state) {
    case "due":
      return "Queued";
    case "delivered":
      return "Delivered";
    case "dead":
      return "Given up";
  }
  return String(state);
}

/** The tone of a delivery's pill: delivered is emerald, queued is muted, given up is red. */
export function deliveryTone(state: CdrDeliveryState): Tone {
  return state === "delivered" ? "ok" : state === "dead" ? "crit" : "idle";
}

/** Whether a Resend is offered: for one given up or already delivered; a queued one will be sent anyway. */
export function canResendDelivery(delivery: Pick<CdrDelivery, "state">): boolean {
  return delivery.state === "dead" || delivery.state === "delivered";
}

/** Why a Resend is not offered, for the tooltip, or null when it is. */
export function whyNotResentDelivery(delivery: Pick<CdrDelivery, "state">): string | null {
  return canResendDelivery(delivery) ? null : "It is still queued and will be sent.";
}

export const DELIVERY_FILTERS: { value: CdrDeliveryState | ""; label: string }[] = [
  { value: "", label: "All" },
  { value: "dead", label: "Given up" },
  { value: "due", label: "Queued" },
  { value: "delivered", label: "Delivered" },
];

/** The receiver in words, for the operator's list. */
export function receiverLabel(receiver: CdrReceiver): string {
  return receiver === "deployment" ? "Operator's receiver" : "Organisation's receiver";
}

/** How many deliveries a list holds at once. */
export const DELIVERY_PAGE = 100;

/** The `before` that reads the page after `deliveries`: the last one's id, or undefined when this page did not
 *  fill (there is nothing after it). */
export function nextDeliveryPage(deliveries: CdrDelivery[], limit: number = DELIVERY_PAGE): number | undefined {
  const last = deliveries[deliveries.length - 1];
  return deliveries.length >= limit && last ? last.id : undefined;
}

/** Why a bulk resend cannot be sent, or null. It needs a receiver and a time, and the time must be one. */
export function resendFromProblem(since: string): string | null {
  if (since.trim() === "") return "Choose the time to queue records from.";
  return Number.isNaN(Date.parse(since)) ? "That is not a time." : null;
}

/** The body of a bulk resend: records that ended at or after `since` (a `datetime-local` value, read in the
 *  browser's zone), as an RFC 3339 time in UTC. */
export function resendFromBody(receiver: CdrReceiver, since: string): CdrResendFrom {
  return { receiver, since: new Date(since).toISOString() };
}
