// What the deployment stores, in words: sizes, the age of the oldest item and what each kind is kept for.
// The numbers are the leader's last measurement (`GET /operator/storage`), never a live scan.

import type { RetentionEffective, StorageKind, StorageKindEntry } from "./api/types";

const LABELS: Record<StorageKind, string> = {
  recordings: "Recorded audio",
  voicemail: "Voicemail",
  transcripts: "Transcripts",
  call_history: "Call history",
  audit_log: "Audit log",
  sip_traces: "SIP traces",
};

export function storageKindLabel(kind: StorageKind): string {
  return LABELS[kind];
}

const UNITS = ["B", "KB", "MB", "GB", "TB"];

/** `5 B`, `1.5 KB`, `10 MB`, `3.0 GB`: powers of 1024, exact below a kilobyte, one decimal under ten. */
export function formatBytes(bytes: number): string {
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  if (unit === 0) return `${bytes} B`;
  return `${value < 10 ? value.toFixed(1) : Math.round(value)} ${UNITS[unit]}`;
}

function days(count: number): string {
  return count === 1 ? "1 day" : `${count} days`;
}

function describe(effective: RetentionEffective): string {
  switch (effective.state) {
    case "forever":
      return "kept for ever";
    case "held":
      return "held, nothing is deleted";
    case "days":
      return days(effective.days);
  }
}

const WINDOW_NAMES: Record<string, string> = {
  voicemail_heard: "heard",
  voicemail_unheard: "not yet heard",
};

/** What the policy keeps the kind for. Voicemail has two windows and names both. */
export function windowsNote(entry: StorageKindEntry): string {
  if (entry.retention.length === 1) return describe(entry.retention[0]!.effective);
  return entry.retention.map((window) => `${WINDOW_NAMES[window.kind] ?? window.kind} ${describe(window.effective)}`).join(", ");
}

const DAY = 86_400_000;

function ageInDays(iso: string, now: Date): number {
  return Math.floor((now.getTime() - Date.parse(iso)) / DAY);
}

/** How old the oldest item is: `today`, `1 day`, `3 days`, or `none` when the kind holds nothing. */
export function oldestNote(oldestAt: string | null, now: Date): string {
  if (oldestAt === null) return "none";
  const age = ageInDays(oldestAt, now);
  return age <= 0 ? "today" : days(age);
}

/**
 * A note when the oldest item is already past the kind's longest window, so what the policy frees is visible
 * before the sweep runs; null otherwise, and always null for a kind kept for ever or held.
 */
export function dueNote(entry: StorageKindEntry, now: Date): string | null {
  if (entry.oldest_at === null) return null;
  const windows = entry.retention.map((window) => window.effective);
  if (windows.some((window) => window.state !== "days")) return null;
  const longest = Math.max(...windows.map((window) => (window.state === "days" ? window.days : 0)));
  return ageInDays(entry.oldest_at, now) > longest ? "the next sweep deletes the oldest" : null;
}
