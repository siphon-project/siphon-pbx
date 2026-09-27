// How a captured SIP exchange reads on a page: what it is, whose it is, and what a duration means for
// it. Kept out of the components so the wording is decided in one place and tested without a browser.

import type { Attributed, ExchangeKind, ExchangeSummary } from "./api/types";
import type { IconName } from "./components/Icon";
import { duration } from "./format";

/** The kinds a list can be narrowed to, in the order the filter offers them. `null` is every kind.
 *
 *  **No keepalive filter**, deliberately. A keepalive is dropped before it is stored, so the filter
 *  could only ever answer "nothing captured", and its empty state read as a misconfiguration —
 *  pointing the reader at their HEP settings for traffic that is working exactly as intended. A filter
 *  that can never match is worse than no filter. `ExchangeKind` keeps the variant because a row
 *  captured by an older release still reads back as one; it is just not something to go looking for. */
export const KINDS: { value: ExchangeKind | null; label: string }[] = [
  { value: "call", label: "Calls" },
  { value: "registration", label: "Registrations" },
  { value: "subscription", label: "Subscriptions" },
  { value: "other", label: "Other" },
  { value: null, label: "Everything" },
];

/** What one exchange is called, in the singular, for a pill beside its first line. */
export function kindLabel(kind: ExchangeKind): string {
  switch (kind) {
    case "call":
      return "call";
    case "registration":
      return "registration";
    case "keepalive":
      return "keepalive";
    case "subscription":
      return "subscription";
    case "media":
      return "media only";
    case "other":
      return "other";
  }
}

/** The tint a kind's tile takes, from the tints the block families already use. */
export function kindTone(kind: ExchangeKind): string {
  switch (kind) {
    case "call":
      return "t-start";
    case "registration":
      return "t-people";
    case "keepalive":
      return "t-route";
    case "subscription":
      return "t-message";
    default:
      return "t-end";
  }
}

/** The line icon a kind is drawn with. */
export function kindIcon(kind: ExchangeKind): IconName {
  switch (kind) {
    case "call":
      return "phone";
    case "registration":
      return "people";
    case "keepalive":
      return "pulse";
    case "subscription":
      return "voicemail";
    case "media":
      return "speaker";
    case "other":
      return "braces";
  }
}

/** Whether a duration says anything about this exchange.
 *
 *  Only a call has a length: a registration or a keepalive is a request and its answer, so the
 *  milliseconds between them measure the network and not the thing being looked at. Showing `0.0s`
 *  against a REGISTER is what made the list read as a list of calls that all failed instantly. */
export function hasLength(kind: ExchangeKind): boolean {
  return kind === "call" || kind === "media";
}

/** How long an exchange lasted, or `null` when a length would say nothing about it. */
export function exchangeLength(exchange: ExchangeSummary): string | null {
  if (!hasLength(exchange.kind)) return null;
  return duration(Math.max(0, Date.parse(exchange.ended_at) - Date.parse(exchange.started_at)));
}

/** Whose an exchange is, as a cell: the organisation, and which of its peers it concerns. */
export interface Whose {
  organisation: string | null;
  /** "extension 202", "trunk Carrier", or null when the organisation was named but no peer of it was. */
  peer: string | null;
}

export function whose(attributed: Attributed | null): Whose {
  if (!attributed) return { organisation: null, peer: null };
  return { organisation: attributed.organisation, peer: peerName(attributed) };
}

/** The peer an exchange names, preferring the extension: the trunk says where a call came from, but the
 *  extension is the one end of it this organisation operates. Both are shown when both are named. */
function peerName(attributed: Attributed): string | null {
  const parts: string[] = [];
  if (attributed.extension) parts.push(`extension ${attributed.extension.id}`);
  if (attributed.trunk) parts.push(`trunk ${attributed.trunk.name ?? "since deleted"}`);
  return parts.length ? parts.join(" · ") : null;
}

/** The one sentence an exchange's own panel opens with. */
export function whoseSentence(attributed: Attributed | null): string {
  if (!attributed) {
    return "This names no organisation on this system: it was addressed to no organisation's SIP domain and crossed no trunk, so only the operator sees it.";
  }
  const peer = peerName(attributed);
  if (peer) return `${capitalise(peer)} of ${attributed.organisation}.`;
  if (attributed.by_flow) return `A flow of ${attributed.organisation} took this call.`;
  return `Addressed to ${attributed.organisation}'s SIP domain, naming no extension or trunk of it.`;
}

function capitalise(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}
