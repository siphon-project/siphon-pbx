// How times and lengths read on screen, in the active language (i18n).

import { intlTag, t } from "./i18n";

/** `4.8 s`, `3:00`, `1:02:03`; under a minute the decimal follows the language (`4,8 s` in Dutch). */
export function duration(milliseconds: number): string {
  if (milliseconds < 60_000) return t("format.seconds", { seconds: milliseconds / 1000 });
  const total = Math.round(milliseconds / 1000);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = String(total % 60).padStart(2, "0");
  return hours ? `${hours}:${String(minutes).padStart(2, "0")}:${seconds}` : `${minutes}:${seconds}`;
}

/** An offset into a call: `0:04.800` */
export function offset(milliseconds: number): string {
  const minutes = Math.floor(milliseconds / 60_000);
  const seconds = Math.floor((milliseconds % 60_000) / 1000);
  const rest = String(milliseconds % 1000).padStart(3, "0");
  return `${minutes}:${String(seconds).padStart(2, "0")}.${rest}`;
}

/** `just now`, `4 min ago`, `3 h ago`, else the date. */
export function ago(iso: string, now: number = Date.now()): string {
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return iso;
  const seconds = Math.max(0, Math.round((now - then) / 1000));
  if (seconds < 45) return t("format.ago.now");
  if (seconds < 3600) return t("format.ago.minutes", { count: Math.round(seconds / 60) });
  if (seconds < 86_400) return t("format.ago.hours", { count: Math.round(seconds / 3600) });
  return day(iso);
}

/** How long until a future moment, such as `in 58 min`; `expired` once it is past. */
export function until(iso: string, now: number = Date.now()): string {
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return iso;
  const seconds = Math.round((then - now) / 1000);
  if (seconds <= 0) return t("format.until.expired");
  if (seconds < 60) return t("format.until.underAMinute");
  if (seconds < 3600) return t("format.until.minutes", { count: Math.round(seconds / 60) });
  if (seconds < 86_400) return t("format.until.hours", { count: Math.round(seconds / 3600) });
  return day(iso);
}

/** A calendar day in the active language, such as `16 Sept 2026` or `16 sep 2026`. */
export function day(iso: string): string {
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return iso;
  return new Date(then).toLocaleDateString(intlTag(), { day: "numeric", month: "short", year: "numeric" });
}

/**
 * A moment as a weekday and a time in a zone, such as `Wed 17:30`: always a 24-hour clock, like
 * the opening hours it sits beside, even where the locale would say `05:30 PM`. The weekday is in the
 * active language unless `locale` names another.
 */
export function weekdayTime(iso: string, timeZone: string, locale: string = intlTag()): string {
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return iso;
  return new Intl.DateTimeFormat(locale, { timeZone, weekday: "short", hour: "2-digit", minute: "2-digit", hourCycle: "h23" }).format(then);
}

/** Initials for an avatar: `Alex Morgan` is `AM`. */
export function initials(name: string): string {
  const words = name.trim().split(/\s+/).filter(Boolean);
  const letters = words.length > 1 ? [words[0]?.[0], words[words.length - 1]?.[0]] : [words[0]?.[0], words[0]?.[1]];
  return letters.filter(Boolean).join("").toUpperCase() || "?";
}

/** How many avatar tints the stylesheet declares, as `--avatar-<n>-bg` and `--avatar-<n>-fg`. */
const AVATAR_TINTS = 6;

/** A stable tint for a person, from their number: one of the stylesheet's avatar pairs. */
export function avatarTint(key: string): { background: string; color: string } {
  let hash = 0;
  for (const character of key) hash = (hash * 31 + character.charCodeAt(0)) >>> 0;
  const tint = (hash % AVATAR_TINTS) + 1;
  return { background: `var(--avatar-${tint}-bg)`, color: `var(--avatar-${tint}-fg)` };
}
