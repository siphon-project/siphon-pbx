// The wide trunk networks waiting for the operator's approval, as the console's Security page lists them.

import type { CarrierNetworkAwaiting } from "./api/types";

/** One network waiting for an approval, and every trunk that names it. */
export interface WaitingNetwork {
  network: string;
  trunks: { organisation: string; trunk: string }[];
}

/** The waiting trunk networks grouped by network, in the order the server listed them: two organisations
 *  that share a carrier name one network, and one approval covers both. */
export function waitingNetworks(awaiting: CarrierNetworkAwaiting[]): WaitingNetwork[] {
  const byNetwork = new Map<string, WaitingNetwork>();
  for (const entry of awaiting) {
    const waiting = byNetwork.get(entry.network) ?? { network: entry.network, trunks: [] };
    waiting.trunks.push({ organisation: entry.organisation_name, trunk: entry.trunk_name });
    byNetwork.set(entry.network, waiting);
  }
  return [...byNetwork.values()];
}

/** What a trunk network must be as narrow as to be exempt with no approval, said for the console. */
export function exemptWithoutApproval(ipv4Prefix: number, ipv6Prefix: number): string {
  return `An IPv4 /${ipv4Prefix} or an IPv6 /${ipv6Prefix}, or narrower, is exempt as the organisation entered it.`;
}
