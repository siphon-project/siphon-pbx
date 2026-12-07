// What the signed-in user may manage, as the console decides what to offer: an administrator, or an operator
// acting as the organisation, everything; a member the sections their permission groups grant.
//
// The API is the boundary, not this file: every route is refused to a member whose groups do not grant its
// section. What this decides is that the console never offers, and never calls, what would only be refused.

import { useSyncExternalStore } from "react";
import type { Me, Section } from "./api/types";

/** The words an administrator reads for a section: its name, and one line on what it lets a member do. */
export interface SectionInfo {
  label: string;
  description: string;
}

/** Keyed by the name the server sends, so the list itself comes from `/permission-groups/sections`. */
export const SECTION_INFO: Record<Section, SectionInfo> = {
  flows: {
    label: "Flows",
    description: "Build, publish and simulate call flows, and read the names of everything a flow can use.",
  },
  schedules: { label: "Schedules", description: "Opening hours and holidays, and the overrides flows branch on." },
  prompts: { label: "Prompts", description: "The recorded and spoken prompts that flows play." },
  queues: { label: "Queues", description: "Who rings when a queue is called, and for how long." },
  extensions: { label: "Extensions", description: "Phones, their sign-in credentials and provisioning links." },
  mailboxes: { label: "Mailboxes", description: "Every mailbox and its messages, not only the member's own." },
  calls: { label: "Calls", description: "Every call in the call log, its path and transcript, not only the member's own." },
  recordings: { label: "Recordings", description: "Every recording: list, play, download and delete, not only the member's own." },
  feature_codes: { label: "Feature codes", description: "The codes callers dial from a phone." },
  trunks: { label: "Trunks", description: "The carriers calls come in from and go out to." },
  settings: {
    label: "Settings",
    description: "Organisation name, languages, dialling plan, outbound flow and mail server.",
  },
  integrations: { label: "Integrations", description: "Microsoft Teams, Arnacon and transfer destinations." },
  data_sharing: {
    label: "Data sharing",
    description:
      "Decides where caller audio and data go: AI providers, the transcriber, the translator, recording delivery, announcement endpoints and voice bots.",
  },
};

/** The label of a section; one the console does not know yet is shown by the name the server gave it. */
export function sectionLabel(section: string): string {
  return (SECTION_INFO as Record<string, SectionInfo | undefined>)[section]?.label ?? section;
}

/** The one-line description of a section, or null for one the console does not know. */
export function sectionDescription(section: string): string | null {
  return (SECTION_INFO as Record<string, SectionInfo | undefined>)[section]?.description ?? null;
}

/** What the signed-in user holds. */
export interface Access {
  /** An administrator, or an operator acting as the organisation: every section, and the pages no group can grant. */
  administrator: boolean;
  /** A member's sections: the union of their permission groups'. */
  sections: readonly Section[];
  /** The organisation's time zone from the session, for a user who may not read the organisation's settings. */
  zone: string | null;
}

/** Nothing but their own: what a member with no permission group holds. */
export const NO_SECTIONS: Access = { administrator: false, sections: [], zone: null };

/** Everything: an administrator, and the state before anybody has signed in. */
export const EVERYTHING: Access = { administrator: true, sections: [], zone: null };

/** What `me` holds. A session with no user is an operator acting as the organisation, who reads as an administrator. */
export function accessOf(me: Me): Access {
  const zone = me.organisation.time_zone;
  if (!me.user || me.user.role === "admin") return { administrator: true, sections: me.user?.sections ?? [], zone };
  return { administrator: false, sections: me.user.sections, zone };
}

/** Whether `access` may use `section`'s routes. */
export function holds(access: Access, section: Section): boolean {
  return access.administrator || access.sections.includes(section);
}

/** Why a control is unavailable for want of `section`: short enough for a tooltip. */
export function missing(section: Section): string {
  return `Ask an administrator for ${section}.`;
}

/** The message for a refusal that names the section a member lacks (`section_required`), or null for any other. */
export function sectionRefusalMessage(code: string, message: string): string | null {
  if (code !== "section_required") return null;
  const named = /\bgrants ([a-z_]+)\s*$/.exec(message)?.[1];
  return named ? `Ask an administrator for ${named}.` : "Ask an administrator for this permission.";
}

let current: Access = EVERYTHING;
const listeners = new Set<() => void>();

/** Remember what the signed-in user holds, before any page that reads it renders. */
export function setAccess(access: Access): void {
  current = access;
  for (const listener of listeners) listener();
}

/** What the signed-in user holds, for code that is not a component. */
export function currentAccess(): Access {
  return current;
}

/** What the signed-in user holds, for a component deciding what to offer. */
export function useAccess(): Access {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => current,
    () => current,
  );
}
