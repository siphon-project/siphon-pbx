// An operator acting as an organisation, as the app sees it: who is in it, how long is left, and which
// controls are closed to them.
//
// The API is the boundary, not this file. Every carve-out here is refused server-side whatever the page
// does; what this adds is that the operator sees an unavailable control and why, rather than a button that
// fails when they press it.

import { useSyncExternalStore } from "react";
import { ApiError } from "./api/client";
import type { ViewInfo } from "./api/types";

/** What an operator acting as an organisation may not do. */
export type CarveOut =
  /** Delete anything. */
  | "destructive"
  /** Issue, rotate or revoke a credential or a secret. */
  | "secret"
  /** Open a recording, a transcript or a summary. */
  | "call-content"
  /** Change what a voice bot is told about the organisation's calls. */
  | "disclosure"
  /** Reach the signed-in account's own way in, which they have none of here. */
  | "own-account";

/** The error code the API answers each refusal with. These strings are the contract, not decoration. */
export const CARVE_OUT_CODES: Record<string, CarveOut> = {
  destructive_in_a_view: "destructive",
  secret_in_a_view: "secret",
  call_content_in_a_view: "call-content",
  disclosure_in_a_view: "disclosure",
  no_account_in_a_view: "own-account",
};

/** Which carve-out an error is, or null when it is any other failure. */
export function carveOutOf(error: unknown): CarveOut | null {
  if (!(error instanceof ApiError)) return null;
  return CARVE_OUT_CODES[error.code] ?? null;
}

/** Why a control is unavailable, short enough for a tooltip and specific enough to act on. */
export function whyUnavailable(carveOut: CarveOut): string {
  switch (carveOut) {
    case "destructive":
      return "Not while acting as this organisation: ask them to delete it.";
    case "secret":
      return "Not while acting as this organisation: a credential set here would still work afterwards.";
    case "call-content":
      return "Not while acting as this organisation: what a caller said stays with the organisation.";
    case "disclosure":
      return "Not while acting as this organisation: who called and on which number is theirs to disclose.";
    case "own-account":
      return "There is no account of yours in this organisation.";
  }
}

/**
 * Why a record holding a stored secret (a trunk's password, a provider's key, the voice bot's secret) cannot
 * be saved, or null when it can. To an operator acting as the organisation such a record is read-only as a
 * whole: its host, base URL or endpoint decide where the secret goes, so moving it while keeping the secret
 * would send the secret somewhere else. A record holding no secret stays theirs to change.
 */
export function whyReadOnly(viewing: ViewInfo | null, holdsASecret: boolean): string | null {
  return viewing && holdsASecret
    ? "Read-only while acting as this organisation: it holds a stored secret, and changing it could send that secret somewhere else. Ask the organisation to change it."
    : null;
}

/** The props that make a control unavailable and say why, or nothing at all outside a session. */
export function unavailable(
  viewing: ViewInfo | null,
  carveOut: CarveOut,
): { disabled: true; title: string } | Record<string, never> {
  return viewing ? { disabled: true, title: whyUnavailable(carveOut) } : {};
}

/** Whole minutes left of a session, floored at zero. A session is time-boxed and the banner says so. */
export function minutesLeft(expiresAt: string, now: Date): number {
  const ends = Date.parse(expiresAt);
  if (Number.isNaN(ends)) return 0;
  return Math.max(0, Math.floor((ends - now.getTime()) / 60_000));
}

let state: ViewInfo | null = null;
const listeners = new Set<() => void>();

/** Remember who is acting as this organisation, from the session probe. Null for its own user. */
export function setViewing(viewing: ViewInfo | null): void {
  state = viewing;
  for (const listener of listeners) listener();
}

/** Who is acting as this organisation, for a page deciding what to offer. */
export function useViewing(): ViewInfo | null {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => state,
    () => state,
  );
}
