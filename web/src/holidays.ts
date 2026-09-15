// Holidays in schedules: a range of days, each covered whole or only between two clock times. The
// rules are the schedule model's, so the editor marks what the API would refuse.

import type { Holiday } from "./api/types";
import { parseClock } from "./clock";

const DAY_MS = 24 * 60 * 60 * 1000;

/** The most days a one-off holiday may cover: a leap year's. */
const MAX_HOLIDAY_DAYS = 366;

/** A `YYYY-MM-DD` date as days since 1970, or null when it is empty or not a calendar date. */
function dayNumber(text: string): number | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(text);
  if (!match) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const time = Date.UTC(year, month - 1, day);
  const date = new Date(time);
  if (date.getUTCFullYear() !== year || date.getUTCMonth() !== month - 1 || date.getUTCDate() !== day) return null;
  return time / DAY_MS;
}

/** Whether a date field holds a calendar date. An empty one does not. */
export function isDate(text: string): boolean {
  return dayNumber(text) !== null;
}

/** Whether an annual holiday from `first` to `last` (`MM-DD`, which compare as text) covers `day`. */
function coversMonthDay(first: string, last: string, day: string): boolean {
  // Across New Year when the last day's month and day come before the first's.
  return first <= last ? first <= day && day <= last : day >= first || day <= last;
}

/**
 * Whether an annual holiday covers every day of a year without 29 February: one that leaves out only
 * that day still covers three years in four whole.
 */
function coversEveryDayOfAYear(from: string, to: string): boolean {
  const first = from.slice(5);
  const last = to.slice(5);
  for (let time = Date.UTC(2001, 0, 1); time < Date.UTC(2002, 0, 1); time += DAY_MS) {
    if (!coversMonthDay(first, last, new Date(time).toISOString().slice(5, 10))) return false;
  }
  return true;
}

/**
 * A calendar date's month and day a year later, as days since 1970. A year after 29 February is
 * 28 February, as the server counts it; `Date.UTC` alone would roll over into March.
 */
function aYearLater(text: string): number {
  const year = Number(text.slice(0, 4)) + 1;
  const month = Number(text.slice(5, 7)) - 1;
  const day = Number(text.slice(8, 10));
  // Day 0 of the next month is the last day of this one.
  const lastDay = new Date(Date.UTC(year, month + 1, 0)).getUTCDate();
  return Date.UTC(year, month, Math.min(day, lastDay)) / DAY_MS;
}

/**
 * Why a holiday's days cannot be saved, or null when they can. A one-off holiday ends on or after the
 * day it starts and covers at most 366 days; an annual one goes by month and day, may run across New
 * Year, is shorter than a year, and cannot cover the whole year. A date that cannot be read is marked
 * on its own instead.
 */
export function rangeProblem(holiday: Pick<Holiday, "from" | "to" | "annual">): string | null {
  const from = dayNumber(holiday.from);
  const to = dayNumber(holiday.to);
  if (from === null || to === null) return null;
  if (holiday.annual) {
    if (to >= aYearLater(holiday.from)) return "A holiday every year has to be shorter than a year.";
    return coversEveryDayOfAYear(holiday.from, holiday.to) ? "Every year, this would cover the whole year." : null;
  }
  if (to < from) return "The last day is before the first. Only a holiday every year runs across New Year.";
  if (to - from + 1 > MAX_HOLIDAY_DAYS) return `A holiday covers at most ${MAX_HOLIDAY_DAYS} days.`;
  return null;
}

/** A holiday starting on another day. One of a single day stays a single day, so its last day moves along. */
export function withFrom(holiday: Holiday, from: string): Holiday {
  return { ...holiday, from, to: holiday.to === holiday.from ? from : holiday.to };
}

/**
 * Holidays as they would be saved, in the shape the API writes back and with any hours in `HH:MM`
 * form, or null while a date cannot be read, the days cannot be saved, a time cannot be read or hours
 * do not end after they start.
 */
export function normaliseHolidays(holidays: Holiday[]): Holiday[] | null {
  const normalised: Holiday[] = [];
  for (const holiday of holidays) {
    if (!isDate(holiday.from) || !isDate(holiday.to) || rangeProblem(holiday) !== null) return null;
    const { name, from, to, annual } = holiday;
    if (!holiday.hours) {
      normalised.push({ name, from, to, annual });
      continue;
    }
    const start = parseClock(holiday.hours.start);
    const end = parseClock(holiday.hours.end, { allowEndOfDay: true });
    if (start === null || end === null || end <= start) return null;
    normalised.push({ name, from, to, hours: { start, end }, annual });
  }
  return normalised;
}
