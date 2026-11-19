// Recording calls another PBX sends (SIPREC): what the settings mean, in words, and the checks the form can
// make before the server does. The server is the judge of what a network is (it refuses one that is too wide or
// has bits set past its prefix); the form only catches what it can see without one: a blank row, or the same
// network twice.

import type { SiprecSettings, SiprecView } from "./api/types";

/** One row of the form. */
export interface SourceRow {
  network: string;
  note: string;
}

/** The rows of a stored view, for the form. */
export function rowsOf(view: SiprecView): SourceRow[] {
  return view.sources.map((source) => ({ network: source.network, note: source.note }));
}

/** What the form would write, trimmed. */
export function toSettings(enabled: boolean, rows: SourceRow[]): SiprecSettings {
  return {
    enabled,
    sources: rows.map((row) => ({ network: row.network.trim(), note: row.note.trim() })),
  };
}

/** Why the form cannot be saved yet, or null. */
export function sourcesProblem(rows: SourceRow[]): string | null {
  const networks = rows.map((row) => row.network.trim());
  if (networks.some((network) => network === "")) return "Every row needs a network, or remove it.";
  const seen = new Set<string>();
  for (const network of networks) {
    if (seen.has(network)) return `${network} is listed twice.`;
    seen.add(network);
  }
  return null;
}

/** What the settings do, in one sentence. */
export function describeSiprec(view: Pick<SiprecView, "enabled" | "sources">, domain?: string | null): string {
  const to = domain ? `sent to ${domain}` : "sent to the organisation's SIP domain";
  if (!view.enabled) return `Off: every SIPREC recording session ${to} is refused.`;
  if (view.sources.length === 0) {
    return `On, but no network is listed, so every SIPREC recording session ${to} is still refused.`;
  }
  const count = view.sources.length === 1 ? "the one network" : `the ${view.sources.length} networks`;
  return `On: a SIPREC recording session ${to} from ${count} below is recorded and kept as a call, and goes out through recording delivery like any recorded call. Any other source is refused.`;
}
