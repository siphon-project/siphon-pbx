// The operator's caps on translated calls, and the translated time a reseller bills by: the pure half, so it can
// be tested without rendering anything.
//
// A cap is how many calls may be translated at once, for one organisation or for the whole deployment. Having
// none is unlimited, and the field says so by being blank. Zero is a cap: nothing of that organisation may be
// translated. The server checks the bound again.

/** The most a cap can be; one past it is no cap, which blank is for. */
export const MAX_TRANSLATION_LIMIT = 100_000;

export type LimitInput = { ok: true; value: number | null } | { ok: false; message: string };

/** What was typed in a cap field: blank is no cap, otherwise a whole number from 0 to the bound. */
export function limitFromInput(text: string): LimitInput {
  const trimmed = text.trim();
  if (trimmed === "") return { ok: true, value: null };
  if (!/^[0-9]+$/.test(trimmed)) {
    return { ok: false, message: "A whole number of calls, or blank for no limit." };
  }
  const value = Number(trimmed);
  if (value > MAX_TRANSLATION_LIMIT) {
    return { ok: false, message: `At most ${MAX_TRANSLATION_LIMIT.toLocaleString("en")} calls at once; blank is no limit.` };
  }
  return { ok: true, value };
}

/** A cap as the field holds it. */
export function limitToInput(limit: number | null): string {
  return limit === null ? "" : String(limit);
}

/** What a cap is, in words. */
export function limitLabel(limit: number | null): string {
  if (limit === null) return "No limit";
  if (limit === 0) return "None allowed";
  return limit === 1 ? "1 call at once" : `${limit} calls at once`;
}

/** How much of a cap is in use: `2 of 3 in use`, or `2 in use` where there is no cap. */
export function inUseNote(inUse: number, limit: number | null): string {
  return limit === null ? `${inUse} in use` : `${inUse} of ${limit} in use`;
}

/** Translated seconds as hours, minutes and seconds: `0:02:05`, `12:00:00`. */
export function formatTranslated(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${hours}:${pad(minutes)}:${pad(rest)}`;
}

/** The month a date is in, as `YYYY-MM` in UTC, the form the server takes and a month field holds. */
export function monthOf(now: Date): string {
  return `${now.getUTCFullYear()}-${String(now.getUTCMonth() + 1).padStart(2, "0")}`;
}
