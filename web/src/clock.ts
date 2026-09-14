// Clock times in schedules, typed on a 24-hour clock whatever clock the browser's locale uses.

import type { WeeklyRule } from "./api/types";

/**
 * A typed clock time in the `HH:MM` form the API takes, or null when it is not a time of day. Hours
 * alone (`9`), a one-digit hour (`9:30`) and digits without a colon (`930`, `0930`) are read too.
 * `24:00` is read only with `allowEndOfDay`: a rule may end at the end of the day, never start there.
 */
export function parseClock(text: string, { allowEndOfDay = false }: { allowEndOfDay?: boolean } = {}): string | null {
  const typed = text.trim();
  const match = /^(\d{1,2})(?::(\d{2}))?$/.exec(typed) ?? /^(\d{1,2})(\d{2})$/.exec(typed);
  if (!match) return null;
  const hour = Number(match[1]);
  const minute = Number(match[2] ?? "0");
  if (minute > 59 || hour > 24) return null;
  if (hour === 24 && (minute !== 0 || !allowEndOfDay)) return null;
  return `${String(hour).padStart(2, "0")}:${String(minute).padStart(2, "0")}`;
}

/**
 * Whether a rule's end is at or before its start, once both times can be read. A rule ends on the day
 * it starts, so such a rule cannot be saved; a time that cannot be read is marked on its own instead.
 */
export function endNotAfterStart(rule: Pick<WeeklyRule, "start" | "end">): boolean {
  const start = parseClock(rule.start);
  const end = parseClock(rule.end, { allowEndOfDay: true });
  // Both are HH:MM, so they compare as text.
  return start !== null && end !== null && end <= start;
}

/**
 * Weekly rules with every time in its `HH:MM` form, or null while any time cannot be read or a rule
 * does not end after it starts.
 */
export function normaliseHours(weekly: WeeklyRule[]): WeeklyRule[] | null {
  const rules: WeeklyRule[] = [];
  for (const rule of weekly) {
    const start = parseClock(rule.start);
    const end = parseClock(rule.end, { allowEndOfDay: true });
    if (start === null || end === null || end <= start) return null;
    rules.push({ ...rule, start, end });
  }
  return rules;
}
