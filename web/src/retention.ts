// How long data is kept: what the settings mean, in words, and the checks a form can make before the server
// does. The server judges the ranges (422) and who may change what (409); the form only catches what it can
// see without one.

import type {
  RetentionEffective,
  RetentionKind,
  RetentionLimits,
  RetentionPolicy,
  RetentionPolicyView,
  RetentionRule,
} from "./api/types";

const LABELS: Record<RetentionKind, string> = {
  call_history: "Call history",
  recordings: "Recorded audio",
  transcripts: "Transcripts",
  voicemail_heard: "Voicemail, heard",
  voicemail_unheard: "Voicemail, not yet heard",
  sip_traces: "SIP traces",
  audit_log: "Audit log",
  delivery_outboxes: "Finished recording uploads",
  cdrs: "Call detail records",
};

export function kindLabel(kind: RetentionKind): string {
  return LABELS[kind];
}

/** What a kind is kept for, in words. */
export function describeEffective(effective: RetentionEffective): string {
  switch (effective.state) {
    case "forever":
      return "Kept for ever";
    case "held":
      return "Kept: the organisation is under legal hold";
    case "days": {
      const days = effective.days === 1 ? "1 day" : `${effective.days} days`;
      return effective.clamped ? `Deleted after ${days} (the stored value was outside the operator's range)` : `Deleted after ${days}`;
    }
  }
}

/** Why `days` cannot be saved for a kind bounded to `min`..`max`, or null. */
export function daysProblem(days: number | null, min: number, max: number): string | null {
  if (days === null) return "Enter a number of days.";
  if (days < min || days > max) return `Choose between ${min} and ${max} days.`;
  return null;
}

/** The form's draft of one kind's rule: empty numbers while being typed. */
export interface RuleDraft {
  enabled: boolean;
  default_days: number | null;
  min_days: number | null;
  max_days: number | null;
  organisations_may_change: boolean;
}

export const MAX_DAYS = 3650;

/** A draft for every kind of the stored policy, a kind with no rule starting from what it falls back to. */
export function draftsOf(view: RetentionPolicyView): Partial<Record<RetentionKind, RuleDraft>> {
  const drafts: Partial<Record<RetentionKind, RuleDraft>> = {};
  for (const entry of view.kinds) {
    if (!entry.swept) continue;
    const fallback = entry.fallback_days ?? 30;
    drafts[entry.kind] = entry.rule
      ? { enabled: true, ...entry.rule }
      : {
          enabled: false,
          default_days: fallback,
          min_days: 1,
          max_days: Math.max(fallback, 365),
          organisations_may_change: false,
        };
  }
  return drafts;
}

/** Why a draft cannot be saved, or null. A disabled draft is no rule at all, so it has no problem. */
export function draftProblem(kind: RetentionKind, draft: RuleDraft): string | null {
  if (!draft.enabled) return null;
  const { default_days: value, min_days: min, max_days: max } = draft;
  if (value === null || min === null || max === null) return `${kindLabel(kind)}: fill in all three numbers.`;
  if (min < 1 || max > MAX_DAYS) return `${kindLabel(kind)}: days run from 1 to ${MAX_DAYS}.`;
  if (!(min <= value && value <= max)) return `${kindLabel(kind)}: the default must lie between the minimum and the maximum.`;
  return null;
}

/** The policy the drafts describe, with the trace size limit in bytes. */
export function policyOf(
  drafts: Partial<Record<RetentionKind, RuleDraft>>,
  limits: RetentionLimits,
): RetentionPolicy {
  const rules: Partial<Record<RetentionKind, RetentionRule>> = {};
  for (const [kind, draft] of Object.entries(drafts) as [RetentionKind, RuleDraft][]) {
    if (!draft.enabled || draft.default_days === null || draft.min_days === null || draft.max_days === null) continue;
    rules[kind] = {
      default_days: draft.default_days,
      min_days: draft.min_days,
      max_days: draft.max_days,
      // Traces are one store for every organisation, so the switch does not exist for them.
      organisations_may_change: kind === "sip_traces" ? false : draft.organisations_may_change,
    };
  }
  return { rules, limits };
}

const GIGABYTE = 1024 ** 3;

/** The size limit as the form shows it, in whole gigabytes (null for none). */
export function gigabytesOf(bytes: number | null): number | null {
  return bytes === null ? null : Math.max(1, Math.round(bytes / GIGABYTE));
}

export function bytesOfGigabytes(gigabytes: number | null): number | null {
  return gigabytes === null ? null : gigabytes * GIGABYTE;
}

export interface ExpiryDisplay {
  locale?: string;
  timeZone?: string;
  /** Now, for a test; the clock otherwise. */
  now?: Date;
}

/**
 * When retention will delete a voicemail message, as a note under it, or null when nothing will. The sweep runs
 * a few times a day, so a message due today or already past due says "today" rather than a date in the past.
 */
export function expiryNote(expiresAt: string | null, display: ExpiryDisplay = {}): string | null {
  if (expiresAt === null) return null;
  const day = (date: Date) =>
    date.toLocaleDateString(display.locale, { day: "numeric", month: "short", year: "numeric", timeZone: display.timeZone });
  const due = new Date(expiresAt);
  const now = display.now ?? new Date();
  return due.getTime() <= now.getTime() || day(due) === day(now) ? "expires today" : `expires ${day(due)}`;
}
