// Overrides as the flow editor and the Overrides page change them. Adding an override block makes
// its own override, so one is never set up somewhere else first.

import { api } from "./api/client";
import type { Toggle } from "./api/types";
import { toast } from "./components/Toasts";
import { refresh } from "./directory";

const NAME = "Override";

/** The first of "Override", "Override 2", "Override 3", ... that none of `taken` is called. */
export function overrideName(taken: string[]): string {
  const names = new Set(taken);
  if (!names.has(NAME)) return NAME;
  for (let index = 2; ; index += 1) {
    const candidate = `${NAME} ${index}`;
    if (!names.has(candidate)) return candidate;
  }
}

/** Make a new override, off, under the first name none of `existing` has, and reload the overrides. */
export async function makeOverride(existing: Toggle[]): Promise<Toggle> {
  const created = await api.toggles.create(overrideName(existing.map((toggle) => toggle.name)), false);
  await refresh("toggles");
  return created;
}

/** Set an override to override, or back to normal, for every flow that uses it, and say which. */
export async function flipOverride(toggle: Toggle, on: boolean): Promise<void> {
  await api.toggles.update(toggle.id, toggle.name, on);
  await refresh("toggles");
  toast(on ? `“${toggle.name}” is set to override` : `“${toggle.name}” is back to normal`);
}
