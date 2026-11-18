// What the organisation's app offers whoever is signed in, decided in one pure place so it can be tested.
//
// The API is the boundary, not this file: a member is refused every route an administrator's page calls,
// whatever the app shows. What this decides is that a member is never offered a page that would only fail,
// and never loads the directory, whose every list is an administrator's.

import type { Me, Role } from "./api/types";
import type { IconName } from "./components/Icon";

/** The parts of the directory a navigation entry shows a count of. */
export type DirectoryCount =
  | "schedules"
  | "toggles"
  | "featureCodes"
  | "extensions"
  | "queues"
  | "mailboxes"
  | "prompts";

export interface NavEntry {
  to: string;
  label: string;
  icon: IconName;
  /** Which part of the directory the entry counts, if it shows a count. */
  count?: DirectoryCount;
}

export interface NavSection {
  label: string;
  entries: NavEntry[];
}

const ADMINISTRATOR: NavSection[] = [
  {
    label: "Overview",
    entries: [
      { to: "/calls", label: "Calls", icon: "pulse" },
      { to: "/recordings", label: "Recordings", icon: "record" },
    ],
  },
  {
    label: "Routing",
    entries: [
      { to: "/flows", label: "Flows", icon: "flows" },
      { to: "/schedules", label: "Schedules", icon: "calendar", count: "schedules" },
      { to: "/overrides", label: "Overrides", icon: "toggle", count: "toggles" },
      { to: "/feature-codes", label: "Feature codes", icon: "keypad", count: "featureCodes" },
    ],
  },
  {
    label: "People",
    entries: [
      { to: "/extensions", label: "Extensions", icon: "phone", count: "extensions" },
      { to: "/queues", label: "Queues", icon: "queue", count: "queues" },
      { to: "/voicemail", label: "Voicemail", icon: "voicemail", count: "mailboxes" },
      { to: "/users", label: "Users", icon: "people" },
    ],
  },
  {
    label: "Media",
    entries: [{ to: "/prompts", label: "Prompts", icon: "speaker", count: "prompts" }],
  },
  {
    label: "System",
    entries: [
      { to: "/trunks", label: "Trunks", icon: "server" },
      { to: "/teams", label: "Microsoft Teams", icon: "speech" },
      { to: "/ai-providers", label: "AI providers", icon: "braces" },
      { to: "/voice-bots", label: "Voice bots", icon: "bot" },
      { to: "/announcement-endpoints", label: "Announcement endpoints", icon: "speaker" },
      { to: "/transcription", label: "Transcription", icon: "speaker" },
      { to: "/recording-delivery", label: "Recording delivery", icon: "record" },
      { to: "/tokens", label: "API tokens", icon: "shield" },
      { to: "/settings", label: "Settings", icon: "settings" },
    ],
  },
];

/** A member's own things. No counts: those come from the directory, which a member does not load. */
const MEMBER: NavSection[] = [
  {
    label: "Yours",
    entries: [
      { to: "/voicemail", label: "Voicemail", icon: "voicemail" },
      { to: "/calls", label: "Calls", icon: "pulse" },
      { to: "/recordings", label: "Recordings", icon: "record" },
      { to: "/you", label: "You", icon: "person" },
    ],
  },
];

/** The role the app is shown for. An operator acting as the organisation has no account in it and reads
 *  what an administrator reads; what they may not do there the API refuses with its own carve-outs. */
export function roleOf(me: Me): Role {
  return me.user?.role ?? "admin";
}

/** The sections of the sidebar for `role`. An operator acting as the organisation sees an administrator's. */
export function navFor(role: Role): NavSection[] {
  return role === "admin" ? ADMINISTRATOR : MEMBER;
}

/** Where the app opens for `role`, and where a path it does not offer sends them. */
export function landingFor(role: Role): string {
  return role === "admin" ? "/flows" : "/voicemail";
}

/** Whether `path` is one of the pages `role` is offered. An administrator's also include the flow editor
 *  (`/flows/:id`) and an account page reached from the account panel. */
export function offers(role: Role, path: string): boolean {
  if (role === "admin" && path === "/you") return true;
  return navFor(role).some((section) =>
    section.entries.some((entry) => path === entry.to || path.startsWith(`${entry.to}/`)),
  );
}

/** How the directory is loaded for `me`: from the per-resource lists for an administrator, from the one
 *  read-only `/directory` route for a member whose permission groups grant `flows` (the lists themselves are
 *  other sections' and would be refused), and not at all for any other member. */
export function directorySource(me: Me): "lists" | "choices" | "none" {
  if (roleOf(me) === "admin") return "lists";
  return me.user?.sections.includes("flows") ? "choices" : "none";
}
