// The deployment's address rules, which the TLS proxy enforces, as the console shows and edits them.
//
// The server checks every list, loads the rules into the proxy as they are saved and refuses rules that would
// shut out the address saving them, so nothing here is a gate. What this adds is reading a list as typed and
// saying what the rules mean, and whether they would refuse the address the console is open from, before
// they are saved.

import { ApiError } from "./api/client";
import type { AddressRules } from "./api/types";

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

/** What the rules mean, in one sentence. */
export function describeAddresses(rules: AddressRules): string {
  if (rules.allow.length + rules.deny.length + rules.console_allow.length === 0) {
    return "No rules: every address may reach this deployment and its console.";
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
  return parts.join(" ");
}

/** What the rules apply to, which the card says whatever they are. */
export const ADDRESS_SCOPE_NOTICE =
  "These rules are enforced by the TLS proxy in front of siphon-pbx, by the address that connects to it: a refused address is answered 403 on every organisation's site and on this console, and its SIP over TLS connection is closed before the handshake. The console list applies to this console alone. Saving loads them into the proxy at once, and nothing is kept if the proxy does not take them.";

/** Whether an error is the server refusing rules that would shut out the address saving them. */
export function addressesWouldRefuseYou(error: unknown): boolean {
  return error instanceof ApiError && error.code === "access_would_refuse_you";
}

/** Whether an error is the proxy's own refusal or absence, which the card shows in place rather than as a
 *  toast, since it is the reason nothing changed. */
export function proxyFailure(error: unknown): boolean {
  return error instanceof ApiError && (error.code === "proxy_refused" || error.code === "proxy_unreachable");
}
