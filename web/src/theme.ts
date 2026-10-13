// Light, dark, or whatever the reader's system prefers: their choice, kept in this browser.
//
// The choice is the `data-theme` attribute on <html>: "light" or "dark", or none for the system's own.
// app.css reads it, and `public/theme.js` sets it from the same storage key before the page paints, so a
// reader who chose dark never sees a flash of light. The two must agree on the key and the values;
// theme.test.ts runs that script against this module to hold them to it.

import { useSyncExternalStore } from "react";

export type ThemeChoice = "system" | "light" | "dark";

export const THEMES: { value: ThemeChoice; label: string; icon: "monitor" | "sun" | "moon" }[] = [
  { value: "system", label: "System", icon: "monitor" },
  { value: "light", label: "Light", icon: "sun" },
  { value: "dark", label: "Dark", icon: "moon" },
];

/** Where the choice is kept, per browser. */
export const THEME_KEY = "siphon-pbx:theme";

/** What a stored value means: "light" and "dark" as they are, anything else the system's choice. */
export function themeFrom(stored: string | null | undefined): ThemeChoice {
  return stored === "light" || stored === "dark" ? stored : "system";
}

/** The choice stored in `storage`, or the system's while there is none or storage cannot be read (a private
 *  window, blocked site data). */
export function readTheme(storage: () => Storage | undefined): ThemeChoice {
  try {
    return themeFrom(storage()?.getItem(THEME_KEY));
  } catch {
    return "system";
  }
}

/** Mark `root` with `choice`: the attribute for light or dark, none for the system's. */
export function applyTheme(
  choice: ThemeChoice,
  root: { setAttribute(name: string, value: string): void; removeAttribute(name: string): void },
): void {
  if (choice === "system") root.removeAttribute("data-theme");
  else root.setAttribute("data-theme", choice);
}

function browserStorage(): Storage | undefined {
  return typeof window === "undefined" ? undefined : window.localStorage;
}

let current: ThemeChoice = readTheme(browserStorage);
const listeners = new Set<() => void>();

/** The reader's choice from now on: shown at once, and kept for their next visit where the browser lets it
 *  be. A browser that refuses storage still shows the choice until the page is left. */
export function setTheme(choice: ThemeChoice): void {
  current = choice;
  try {
    const storage = browserStorage();
    if (choice === "system") storage?.removeItem(THEME_KEY);
    else storage?.setItem(THEME_KEY, choice);
  } catch {
    // Kept for this page only; nothing else to do about a browser that will not store it.
  }
  if (typeof document !== "undefined") applyTheme(choice, document.documentElement);
  for (const listener of listeners) listener();
}

/** The reader's choice. */
export function useTheme(): ThemeChoice {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => current,
    () => current,
  );
}
