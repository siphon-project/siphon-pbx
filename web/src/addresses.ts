// The deployment's address rules, which the TLS proxy enforces, as the console shows and edits them.
//
// The server checks every list, loads the rules into the proxy as they are saved and refuses rules that would
// shut out the address saving them, so nothing here is a gate. What this adds is reading a list as typed and
// saying what the rules mean, and whether they would refuse the address the console is open from, before
// they are saved.

import { ApiError } from "./api/client";
import type { AddressRules, RateLimit, RateLimitBounds } from "./api/types";

/** The entries of a list as typed: separated by commas, spaces or new lines, each once. */
export function parseNetworks(text: string): string[] {
  const networks: string[] = [];
  for (const entry of text.split(/[\s,]+/)) {
    const trimmed = entry.trim();
    if (trimmed !== "" && !networks.includes(trimmed)) networks.push(trimmed);
  }
  return networks;
}

/** A list as the form shows it. */
export function writtenNetworks(networks: string[]): string {
  return networks.join(", ");
}

function parseAddress(text: string): number[] | null {
  if (text.includes(".")) {
    const parts = text.split(".");
    if (parts.length !== 4) return null;
    const bytes = parts.map((part) => (/^[0-9]{1,3}$/.test(part) ? Number(part) : NaN));
    return bytes.every((byte) => Number.isInteger(byte) && byte <= 255) ? bytes : null;
  }
  if (!text.includes(":")) return null;
  const halves = text.split("::");
  if (halves.length > 2) return null;
  const groups = (half: string) => (half === "" ? [] : half.split(":"));
  const head = groups(halves[0] ?? "");
  const tail = halves.length === 2 ? groups(halves[1] ?? "") : [];
  const missing = 8 - head.length - tail.length;
  if (halves.length === 1 ? missing !== 0 : missing < 1) return null;
  const all = [...head, ...Array<string>(halves.length === 2 ? missing : 0).fill("0"), ...tail];
  const bytes: number[] = [];
  for (const group of all) {
    if (!/^[0-9a-fA-F]{1,4}$/.test(group)) return null;
    const value = parseInt(group, 16);
    bytes.push(value >> 8, value & 0xff);
  }
  return bytes;
}

/** Whether `network` (CIDR form, or one address) holds `address`; null when either is not one the browser
 *  can read, in which case the server's answer is what decides. */
export function holds(network: string, address: string): boolean | null {
  const [base, prefixText] = network.split("/");
  const baseBytes = parseAddress(base ?? "");
  const addressBytes = parseAddress(address);
  if (!baseBytes || !addressBytes) return null;
  if (baseBytes.length !== addressBytes.length) return false;
  const bits = baseBytes.length * 8;
  const prefix = prefixText === undefined ? bits : /^[0-9]{1,3}$/.test(prefixText) ? Number(prefixText) : NaN;
  if (!Number.isInteger(prefix) || prefix > bits) return null;
  for (let bit = 0; bit < prefix; bit += 1) {
    const byte = Math.floor(bit / 8);
    const mask = 0x80 >> bit % 8;
    if (((baseBytes[byte] ?? 0) & mask) !== ((addressBytes[byte] ?? 0) & mask)) return false;
  }
  return true;
}

/** What the rules make of `address` at the console: "refused", "allowed", or null when a network in them is
 *  not one the browser can read. The same meaning the proxy and the server give them. */
export function verdictAtConsole(rules: AddressRules, address: string): "refused" | "allowed" | null {
  const any = (list: string[]) => {
    let unknown = false;
    for (const network of list) {
      const held = holds(network, address);
      if (held) return true;
      if (held === null) unknown = true;
    }
    return unknown ? null : false;
  };
  const denied = any(rules.deny);
  if (denied) return "refused";
  for (const list of [rules.allow, rules.console_allow]) {
    if (list.length === 0) continue;
    const allowed = any(list);
    if (allowed === null) return null;
    if (!allowed) return "refused";
  }
  return denied === null ? null : "allowed";
}

/** The rate limit in words. */
export function describeRateLimit(limit: RateLimit): string {
  const window = limit.window_seconds === 1 ? "second" : `${limit.window_seconds} seconds`;
  return `At most ${limit.events} requests from one address in any ${window}.`;
}

/** Why `limit` would be refused, in the server's terms, or null when it is within `bounds`. The server checks
 *  it again; this only says so before a save. */
export function rateLimitProblem(limit: RateLimit, bounds: RateLimitBounds): string | null {
  const { events, window_seconds: window } = limit;
  if (!Number.isInteger(events) || !Number.isInteger(window)) return "Requests and seconds are whole numbers.";
  if (window < bounds.min_window_seconds || window > bounds.max_window_seconds) {
    return `The window is ${bounds.min_window_seconds} to ${bounds.max_window_seconds} seconds.`;
  }
  if (events > bounds.max_events) return `At most ${bounds.max_events} requests in the window.`;
  if (events < bounds.min_events) {
    return `At least ${bounds.min_events} requests in the window: one load of the console costs about thirty.`;
  }
  if (events * 60 < window * bounds.min_events_per_minute) {
    return `At least ${bounds.min_events_per_minute} requests a minute, or a console left open would be refused.`;
  }
  return null;
}

/** The rate limit as the form holds it: off, or a number of requests and a window in seconds, as typed. */
export interface RateLimitDraft {
  on: boolean;
  events: string;
  windowSeconds: string;
}

/** The form's fields for `limit`, with the floor filled in when there is none. */
export function rateLimitDraftOf(limit: RateLimit | null | undefined, bounds: RateLimitBounds): RateLimitDraft {
  return limit
    ? { on: true, events: String(limit.events), windowSeconds: String(limit.window_seconds) }
    : { on: false, events: String(bounds.min_events), windowSeconds: "60" };
}

/** The limit the form says, or null when it is off. A field that is not a number reads as NaN, which
 *  [`rateLimitProblem`] names. */
export function rateLimitOfDraft(draft: RateLimitDraft): RateLimit | null {
  if (!draft.on) return null;
  const number = (text: string) => (/^\s*[0-9]+\s*$/.test(text) ? Number(text) : NaN);
  return { events: number(draft.events), window_seconds: number(draft.windowSeconds) };
}

/** What the rules mean, in one sentence. */
export function describeAddresses(rules: AddressRules): string {
  const limit = rules.rate_limit ? ` ${describeRateLimit(rules.rate_limit)}` : "";
  if (rules.allow.length + rules.deny.length + rules.console_allow.length === 0) {
    return rules.rate_limit
      ? `Every address may reach this deployment and its console.${limit}`
      : "No rules: every address may reach this deployment and its console, as often as it likes.";
  }
  const parts: string[] = [];
  parts.push(
    rules.allow.length === 0
      ? "Every address may reach the deployment"
      : `Only ${writtenNetworks(rules.allow)} may reach the deployment`,
  );
  if (rules.deny.length > 0) parts[0] += `, except ${writtenNetworks(rules.deny)}`;
  parts[0] += ".";
  if (rules.console_allow.length > 0) {
    parts.push(`The console only from ${writtenNetworks(rules.console_allow)}.`);
  }
  return parts.join(" ") + limit;
}

/** What the rules apply to, which the card says whatever they are. */
export const ADDRESS_SCOPE_NOTICE =
  "These rules are enforced by the TLS proxy in front of siphon-pbx, by the address that connects to it: a refused address is answered 403 on every organisation's site and on this console, and its SIP over TLS connection is closed before the handshake. The console list applies to this console alone. A rate limit answers an address past it 429 on every site; SIP over TLS is not limited. Saving loads them into the proxy at once, and nothing is kept if the proxy does not take them.";

/** Whether an error is the server refusing rules that would shut out the address saving them. */
export function addressesWouldRefuseYou(error: unknown): boolean {
  return error instanceof ApiError && error.code === "access_would_refuse_you";
}

/** Whether an error is the proxy's own refusal or absence, which the card shows in place rather than as a
 *  toast, since it is the reason nothing changed. */
export function proxyFailure(error: unknown): boolean {
  return error instanceof ApiError && (error.code === "proxy_refused" || error.code === "proxy_unreachable");
}
