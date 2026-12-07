// What the organisation's app offers whoever is signed in, decided in one pure place so it can be tested.
//
// The API is the boundary, not this file: a member is refused every route of a section their permission
// groups do not grant, whatever the app shows. What this decides is that a member is never offered a page
// that would only fail, and loads of the directory only what they may read.

import type { Me, Role, Section } from "./api/types";
import { type Access, accessOf, holds } from "./sections";
import type { IconName } from "./components/Icon";

/** The parts of the directory, by the name `directory.ts` keys them with. */
export type DirectoryPart =
  | "extensions"
  | "prompts"
  | "mailboxes"
  | "schedules"
  | "toggles"
  | "featureCodes"
  | "queues"
  | "trunks"
  | "numbers"
  | "voiceBots"
  | "announcementEndpoints"
  | "providedVoiceBot"
  | "providedAnnouncementEndpoint"
  | "transferDestinations";

const ALL_PARTS: DirectoryPart[] = [
  "extensions",
  "prompts",
  "mailboxes",
  "schedules",
  "toggles",
  "featureCodes",
  "queues",
  "trunks",
  "numbers",
  "voiceBots",
  "announcementEndpoints",
  "providedVoiceBot",
  "providedAnnouncementEndpoint",
  "transferDestinations",
];

/** The parts of the directory a navigation entry shows a count of. */
export type DirectoryCount =
  | "schedules"
  | "toggles"
  | "featureCodes"
  | "extensions"
  | "queues"
  | "mailboxes"
  | "prompts";

/** What an entry needs of whoever is offered it. */
export type Needs =
  /** A section a permission group can grant a member. */
  | Section
  /** Nothing a group can grant: an administrator's. */
  | "administrator"
  /** Every signed-in user's own: voicemail, calls and recordings (a section widens what the API shows). */
  | "everyone"
  /** A member's own account page; an administrator reaches theirs from the account panel. */
  | "members";

export interface NavEntry {
  to: string;
  label: string;
  icon: IconName;
  needs: Needs;
  /** A section that widens what the page shows without being needed to open it (voicemail, calls). */
  widenedBy?: Section;
  /** Which part of the directory the entry counts, if it shows a count. */
  count?: DirectoryCount;
}

export interface NavSection {
  label: string;
  entries: NavEntry[];
}

/** The one list. An entry is offered to whoever it needs is held by: an administrator is offered all but the
 *  members-only ones, a member their `everyone` and `members` entries and those of the sections they hold. */
const NAVIGATION: NavSection[] = [
  {
    label: "Overview",
    entries: [
      { to: "/calls", label: "Calls", icon: "pulse", needs: "everyone", widenedBy: "calls" },
      { to: "/call-records", label: "Call records", icon: "transcript", needs: "calls" },
      { to: "/recordings", label: "Recordings", icon: "record", needs: "everyone", widenedBy: "recordings" },
    ],
  },
  {
    label: "Routing",
    entries: [
      { to: "/flows", label: "Flows", icon: "flows", needs: "flows" },
      { to: "/schedules", label: "Schedules", icon: "calendar", needs: "schedules", count: "schedules" },
      { to: "/overrides", label: "Overrides", icon: "toggle", needs: "schedules", count: "toggles" },
      { to: "/feature-codes", label: "Feature codes", icon: "keypad", needs: "feature_codes", count: "featureCodes" },
    ],
  },
  {
    label: "People",
    entries: [
      { to: "/extensions", label: "Extensions", icon: "phone", needs: "extensions", count: "extensions" },
      { to: "/queues", label: "Queues", icon: "queue", needs: "queues", count: "queues" },
      { to: "/voicemail", label: "Voicemail", icon: "voicemail", needs: "everyone", widenedBy: "mailboxes", count: "mailboxes" },
      { to: "/users", label: "Users", icon: "people", needs: "administrator" },
    ],
  },
  {
    label: "Media",
    entries: [{ to: "/prompts", label: "Prompts", icon: "speaker", needs: "prompts", count: "prompts" }],
  },
  {
    label: "System",
    entries: [
      { to: "/trunks", label: "Trunks", icon: "server", needs: "trunks" },
      { to: "/teams", label: "Microsoft Teams", icon: "speech", needs: "integrations" },
      { to: "/whatsapp", label: "WhatsApp", icon: "speech", needs: "integrations" },
      { to: "/arnacon", label: "Arnacon", icon: "mobile", needs: "integrations" },
      { to: "/ai-providers", label: "AI providers", icon: "braces", needs: "data_sharing" },
      { to: "/voice-bots", label: "Voice bots", icon: "bot", needs: "data_sharing" },
      { to: "/announcement-endpoints", label: "Announcement endpoints", icon: "speaker", needs: "data_sharing" },
      { to: "/transcription", label: "Transcription", icon: "speaker", needs: "data_sharing" },
      { to: "/translator", label: "Translator", icon: "speech", needs: "data_sharing" },
      { to: "/recording-delivery", label: "Recording delivery", icon: "record", needs: "data_sharing" },
      { to: "/cdr-delivery", label: "CDR delivery", icon: "transcript", needs: "data_sharing" },
      { to: "/tokens", label: "API tokens", icon: "shield", needs: "administrator" },
      { to: "/settings", label: "Settings", icon: "settings", needs: "settings" },
    ],
  },
  {
    label: "Yours",
    entries: [{ to: "/you", label: "You", icon: "person", needs: "members" }],
  },
];

/** Whether `access` is offered `entry`. */
function offered(access: Access, entry: NavEntry): boolean {
  switch (entry.needs) {
    case "everyone":
      return true;
    case "administrator":
      return access.administrator;
    case "members":
      return !access.administrator;
    default:
      return holds(access, entry.needs);
  }
}

/** Whether an entry's count may show: the directory part it counts is loaded for whoever holds the section that
 *  owns it (and for an administrator), never from the read-only names a flow designer gets, which would count
 *  what the page itself does not show. */
export function showsCount(access: Access, entry: NavEntry): boolean {
  if (!entry.count) return false;
  if (access.administrator) return true;
  const owner = entry.widenedBy ?? (entry.needs === "everyone" || entry.needs === "members" || entry.needs === "administrator" ? null : entry.needs);
  return owner !== null && holds(access, owner);
}

/** The role the app is shown for. An operator acting as the organisation has no account in it and reads
 *  what an administrator reads; what they may not do there the API refuses with its own carve-outs. */
export function roleOf(me: Me): Role {
  return me.user?.role ?? "admin";
}

/** The sections of the sidebar for `access`: each entry it is offered, and no section left empty. */
export function navFor(access: Access): NavSection[] {
  return NAVIGATION.map((section) => ({ ...section, entries: section.entries.filter((entry) => offered(access, entry)) })).filter(
    (section) => section.entries.length > 0,
  );
}

/** Where the app opens, and where a path it does not offer sends them: the flows for whoever may build them,
 *  otherwise a member's voicemail. */
export function landingFor(access: Access): string {
  return holds(access, "flows") ? "/flows" : "/voicemail";
}

/** Whether `path` is one of the pages `access` is offered. The flow editor (`/flows/:id`) is the flows page's,
 *  and an administrator reaches their own account page (`/you`) from the account panel. */
export function offers(access: Access, path: string): boolean {
  if (access.administrator && path === "/you") return true;
  return navFor(access).some((section) =>
    section.entries.some((entry) => path === entry.to || path.startsWith(`${entry.to}/`)),
  );
}

/** The parts of the directory a section owns the lists of. `voiceBots`, the provided bot and the announcement
 *  endpoints are data sharing's, transfer destinations are integrations'. */
const PARTS_OF: Record<Section, DirectoryPart[]> = {
  flows: [],
  schedules: ["schedules", "toggles"],
  prompts: ["prompts"],
  queues: ["queues"],
  extensions: ["extensions"],
  mailboxes: ["mailboxes"],
  calls: [],
  recordings: [],
  feature_codes: ["featureCodes"],
  trunks: ["trunks", "numbers"],
  settings: [],
  integrations: ["transferDestinations"],
  data_sharing: ["voiceBots", "announcementEndpoints", "providedVoiceBot", "providedAnnouncementEndpoint"],
};

/** The parts of the directory `access` may read from their own lists: all for an administrator, and for a
 *  member the parts of the sections they hold. */
export function listedParts(access: Access): DirectoryPart[] {
  if (access.administrator) return ALL_PARTS;
  return access.sections.flatMap((section) => PARTS_OF[section] ?? []);
}

/** How the directory is loaded for `me`: from the per-resource lists for an administrator, from the one
 *  read-only `/directory` route for a member whose permission groups grant `flows` (what it carries beyond
 *  the lists they hold themselves), from the lists of the sections a member holds when they hold no `flows`,
 *  and not at all for a member with nothing to read. */
export function directorySource(me: Me): "lists" | "choices" | "none" {
  const access = accessOf(me);
  if (access.administrator) return "lists";
  if (holds(access, "flows")) return "choices";
  return listedParts(access).length > 0 ? "lists" : "none";
}
