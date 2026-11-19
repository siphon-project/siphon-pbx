// The Recordings page's decisions, kept out of the component so they can be tested: what a filter asks the
// API for, and how a recording is named and described.

import type { CallDirection, CallRecordingPart, Recording, RecordingFormat, RecordingSource } from "./api/types";

/** What the page filters on. Dates are the `YYYY-MM-DD` a date input gives, in the browser's own zone. */
export interface RecordingFilter {
  from: string;
  to: string;
  source: RecordingSource | "";
}

export const NO_FILTER: RecordingFilter = { from: "", to: "", source: "" };

/** How many recordings a page asks for. */
export const PAGE = 50;

/** Local midnight of a `YYYY-MM-DD`, as the instant the API takes; null for anything else. */
function startOfDay(date: string): Date | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date);
  if (!match) return null;
  const [, year, month, day] = match;
  return new Date(Number(year), Number(month) - 1, Number(day));
}

/** The query string for one page of `filter`, after `cursor` when there is one.
 *
 * The `to` date is the whole of that day: the API's `to` is exclusive, so it is sent as the next day's
 * midnight. Both are the browser's own midnight, which is the day the person picking it meant. */
export function recordingsQuery(filter: RecordingFilter, cursor: string | null = null, limit: number = PAGE): string {
  const parameters = new URLSearchParams();
  parameters.set("limit", String(limit));
  const from = startOfDay(filter.from);
  if (from) parameters.set("from", from.toISOString());
  const to = startOfDay(filter.to);
  if (to) {
    to.setDate(to.getDate() + 1);
    parameters.set("to", to.toISOString());
  }
  if (filter.source) parameters.set("source", filter.source);
  if (cursor) parameters.set("cursor", cursor);
  return `?${parameters.toString()}`;
}

/** The extension a recording is saved with: Ogg Opus is `.ogg` (the `.opus` the engine writes is for the
 * volume it lands on, and a browser or a player is happier with the container's own name). */
export function recordingExtension(format: RecordingFormat): string {
  return format === "ogg_opus" ? "ogg" : "wav";
}

/** The file name a download is saved under, with the extension its format has. */
export function recordingFileName(recording: Pick<Recording, "id" | "format">): string {
  return `recording-${recording.id}.${recordingExtension(recording.format)}`;
}

/** The file name one part of a call's recording is saved under, for the format that part was stored as. */
export function callPartFileName(callId: string, part: Pick<CallRecordingPart, "position" | "format">): string {
  return `call-${callId}-part-${part.position}.${recordingExtension(part.format)}`;
}

export function directionLabel(direction: CallDirection | null): string {
  switch (direction) {
    case null:
      return "Not known";
    case "inbound":
      return "In";
    case "outbound":
      return "Out";
    case "internal":
      return "Internal";
  }
}

export function sourceLabel(source: RecordingSource): string {
  return source === "own" ? "This PBX" : "SIPREC";
}

/** The format and channel count in a few words, such as "WAV, mono". */
export function formatLabel(format: RecordingFormat, channels: number): string {
  const encoding = format === "ogg_opus" ? "Ogg Opus" : "WAV";
  const layout = channels === 1 ? "mono" : channels === 2 ? "stereo" : `${channels} channels`;
  return `${encoding}, ${layout}`;
}

/** Where the call log opens on a recording's call: by its SIP Call-ID, which is how the log finds a call,
 * and its id, which tells apart two calls that reused one Call-ID. */
export function callLink(recording: Pick<Recording, "call">): string {
  const parameters = new URLSearchParams({ call_id: recording.call.sip_call_id, open: recording.call.id });
  return `/calls?${parameters.toString()}`;
}

/** A size in bytes, as storage is usually read. */
export function storage(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
