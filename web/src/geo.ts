// The deployment's own country and network rules, as the console shows and edits them, and what a page says
// when an address is refused.
//
// The server decides every request, call and registration by these rules, refuses a rule whose database is
// not loaded, and refuses rules that would shut out the address saving them, so nothing here is a gate. What
// this adds is reading a list as typed and saying what the rules mean before they are saved.

import { ApiError } from "./api/client";
import type { GeoAsn, GeoCountry, GeoDatabaseState, GeoDimension, GeoRules, GeoStatus } from "./api/types";

export const UNKNOWN = "UNK";

/** What the refused page says: whose rules refuse the address, and who can change that. */
export function accessRefusedText(byDeployment: boolean): string {
  return byDeployment
    ? "This service is not available from the address you are connecting from. Only the operator of this service can change that."
    : "This organisation only allows certain addresses to use it, and the one you are connecting from is not one of them. Ask an administrator of the organisation to allow it, or connect from an allowed network.";
}

/** The entries of a list as typed: separated by commas, spaces or new lines. */
function entries(text: string): string[] {
  return text
    .split(/[\s,]+/)
    .map((entry) => entry.trim())
    .filter((entry) => entry !== "");
}

/** Countries as typed (`NL, DE, UNK`), upper-cased, or the first entry that is not one. */
export function parseCountries(text: string): { countries: GeoCountry[] } | { error: string } {
  const countries: GeoCountry[] = [];
  for (const entry of entries(text)) {
    const upper = entry.toUpperCase();
    if (upper !== UNKNOWN && !/^[A-Z]{2}$/.test(upper)) {
      return { error: `${entry} is not a country: use a two-letter code such as NL, or ${UNKNOWN}` };
    }
    if (!countries.includes(upper)) countries.push(upper);
  }
  return { countries };
}

/** Networks as typed (`64496, AS64497, UNK`), or the first entry that is not one. */
export function parseAsns(text: string): { asns: GeoAsn[] } | { error: string } {
  const asns: GeoAsn[] = [];
  for (const entry of entries(text)) {
    const upper = entry.toUpperCase();
    let asn: GeoAsn;
    if (upper === UNKNOWN) asn = UNKNOWN;
    else {
      const digits = upper.startsWith("AS") ? upper.slice(2) : upper;
      const number = /^[0-9]{1,10}$/.test(digits) ? Number(digits) : NaN;
      if (!Number.isInteger(number) || number > 4294967295) {
        return { error: `${entry} is not a network: use an AS number such as 64496, or ${UNKNOWN}` };
      }
      asn = number;
    }
    if (!asns.includes(asn)) asns.push(asn);
  }
  return { asns };
}

/** A list as the form shows it. */
export function written(list: (GeoCountry | GeoAsn)[]): string {
  return list.map(String).join(", ");
}

/** Whether there is a database for the dimension in use: loaded, or refused with the one before still in use. */
export function inUse(state: GeoDatabaseState): boolean {
  return state.state === "loaded" || (state.state === "refused" && state.in_use !== null);
}

/** Whether geo can be set at all: some database is in use. */
export function available(status: GeoStatus): boolean {
  return inUse(status.country) || inUse(status.asn);
}

/** One database, in a line. */
export function describeDatabase(state: GeoDatabaseState): string {
  const built = (epoch: number) => new Date(epoch * 1000).toISOString().slice(0, 10);
  switch (state.state) {
    case "loaded":
      return `${state.database_type}, built ${built(state.build_epoch)}`;
    case "absent":
      return "Not present";
    case "refused":
      return state.in_use
        ? `A new file was refused (${state.reason}); ${state.in_use.database_type} built ${built(state.in_use.build_epoch)} is still in use`
        : `Refused: ${state.reason}`;
  }
}

const DIMENSION: Record<GeoDimension, string> = { country: "country", asn: "network (ASN)" };

/** The banner for rules being ignored because their database is gone, or null when none are. */
export function ignoredBanner(status: GeoStatus): string | null {
  if (status.ignored.length === 0) return null;
  const names = status.ignored.map((dimension) => DIMENSION[dimension]).join(" and ");
  return `The ${names} rules are being ignored: their database is not loaded, so every address passes them. Put the database back in the geo directory, or clear the rules.`;
}

function describeLists(what: string, allow: unknown[], deny: unknown[]): string | null {
  if (allow.length === 0 && deny.length === 0) return null;
  const allowed = allow.length === 0 ? `every ${what}` : `only ${written(allow as (GeoCountry | GeoAsn)[])}`;
  return deny.length === 0 ? allowed : `${allowed}, except ${written(deny as (GeoCountry | GeoAsn)[])}`;
}

/** What the rules mean, in one sentence. */
export function describeGeo(rules: GeoRules): string {
  const countries = describeLists("country", rules.countries.allow, rules.countries.deny);
  const networks = describeLists("network", rules.asns.allow, rules.asns.deny);
  if (!countries && !networks) return "No rules: every country and network may reach this deployment.";
  const parts = [countries && `Countries: ${countries}.`, networks && `Networks: ${networks}.`].filter(Boolean);
  return parts.join(" ");
}

/** A warning about a rule set that is easy to get wrong, or null when there is none. */
export function warningFor(rules: GeoRules): string | null {
  const allowsUnknown = (list: unknown[]) => list.includes(UNKNOWN);
  if (rules.countries.allow.length > 0 && !allowsUnknown(rules.countries.allow)) {
    return `An allow list refuses every address it does not name, ${UNKNOWN} included: private networks, loopback and anything the database cannot place. That can be your own carrier's or Microsoft's addresses too.`;
  }
  if (rules.asns.allow.length > 0 && !allowsUnknown(rules.asns.allow)) {
    return `A network allow list refuses every address it does not name, ${UNKNOWN} included.`;
  }
  return null;
}

/** What the rules apply to, which the card says whatever they are. */
export const SCOPE_NOTICE =
  "These rules are the deployment's: they apply to every organisation's web interface, this console, every call and every phone registration. A refused call is answered 403 and a phone at a refused address cannot register. Rules whose database disappears are ignored rather than enforced, so a missing file never locks anybody out.";

/** Where the databases come from. */
export const LICENCE_NOTICE =
  "The databases are MaxMind's GeoLite2 (or GeoIP2) Country and ASN files, downloaded by you under your own MaxMind licence and put in the geo directory. siphon-pbx never downloads them, and reads a file again when it changes.";

/** Whether an error is the server refusing rules that would shut out the address saving them. */
export function wouldRefuseYou(error: unknown): boolean {
  return error instanceof ApiError && error.code === "access_would_refuse_you";
}
