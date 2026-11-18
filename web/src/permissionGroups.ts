// Permission groups as the Users page shows and edits them: the groups a person is in, the sections on offer
// with what each lets a member do, and the small decisions the form makes. The API is what enforces them.

import type { PermissionGroup, Section } from "./api/types";
import { sectionDescription, sectionLabel } from "./sections";

/** The groups `userId` is in, in the order the groups are listed. */
export function groupsOf(groups: PermissionGroup[], userId: string): PermissionGroup[] {
  return groups.filter((group) => group.members.includes(userId));
}

/** One section on offer: its name as the server sends it, how it reads, and what it lets a member do (null
 *  for a section this console does not know yet, which is then shown by its name alone). */
export interface SectionChoice {
  name: Section;
  label: string;
  description: string | null;
}

/** The sections the server offers, with their words. The list is the server's: none is added or dropped here. */
export function sectionChoices(names: Section[]): SectionChoice[] {
  return names.map((name) => ({ name, label: sectionLabel(name), description: sectionDescription(name) }));
}

/** `sections` with `name` in it or out of it, in the order the server lists them. */
export function withSection(sections: Section[], offered: Section[], name: Section, on: boolean): Section[] {
  const held = new Set(sections);
  if (on) held.add(name);
  else held.delete(name);
  // Anything held that the server no longer offers stays, after the rest: dropping it silently would be a change nobody asked for.
  return [...offered.filter((section) => held.has(section)), ...sections.filter((section) => !offered.includes(section) && held.has(section))];
}

/** Whether two lists name the same things, in any order. */
export function sameSet(first: string[], second: string[]): boolean {
  const a = new Set(first);
  const b = new Set(second);
  return a.size === b.size && [...a].every((entry) => b.has(entry));
}

/** What stops a group being saved, or null. The name is its only required field. */
export function groupProblem(name: string): string | null {
  return name.trim() === "" ? "Give the group a name." : null;
}

/** A one-line reading of what a group grants, for the list. */
export function sectionsSummary(sections: Section[]): string {
  return sections.length === 0 ? "nothing yet" : sections.map(sectionLabel).join(", ");
}
