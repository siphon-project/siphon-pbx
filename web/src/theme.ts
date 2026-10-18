// Light, dark, or whatever the reader's system prefers: their choice, kept in this browser.
//
// The choice is the `data-theme` attribute on <html>: "light" or "dark", or none for the system's own.
// app.css reads it, and `public/theme.js` sets it from the same storage key before the page paints, so a
// reader who chose dark never sees a flash of light. The two must agree on the key and the values;
// theme.test.ts runs that script against this module to hold them to it.
//
// A brand may have a default theme, which the server writes onto <html> as the same attribute. It is what a
// reader sees until they choose: every choice is stored, "system" included, so a reader who picks System
// keeps following their system rather than falling back to the brand's default.

import { useSyncExternalStore } from "react";

export type ThemeChoice = "system" | "light" | "dark";

export const THEMES: { value: ThemeChoice; label: string; icon: "monitor" | "sun" | "moon" }[] = [
  { value: "system", label: "System", icon: "monitor" },
  { value: "light", label: "Light", icon: "sun" },
  { value: "dark", label: "Dark", icon: "moon" },
];

/** Where the choice is kept, per browser. */
export const THEME_KEY = "siphon-pbx:theme";

/** What a value means as a choice: "light", "dark" and "system" as they are, anything else none. */
export function choiceFrom(value: string | null | undefined): ThemeChoice | undefined {
  return value === "light" || value === "dark" || value === "system" ? value : undefined;
}

/** What a stored value means: "light" and "dark" as they are, anything else the system's choice. */
export function themeFrom(stored: string | null | undefined): ThemeChoice {
  return stored === "light" || stored === "dark" ? stored : "system";
}

/** The page's root as far as the theme goes: the attribute the server and `public/theme.js` set. */
export interface ThemeRoot {
  getAttribute(name: string): string | null;
}

/** The choice stored in `storage`; while there is none, or storage cannot be read (a private window,
 *  blocked site data), the theme the page was opened in (`root`'s attribute: the brand's default where it
 *  has one), and the system's without a page. */
export function readTheme(storage: () => Storage | undefined, root?: ThemeRoot): ThemeChoice {
  let stored: ThemeChoice | undefined;
  try {
    stored = choiceFrom(storage()?.getItem(THEME_KEY));
  } catch {
    stored = undefined;
  }
  return stored ?? themeFrom(root?.getAttribute("data-theme"));
}

/** Keep `choice` in `storage`, "system" too: stored, it says the reader chose their system, where nothing
 *  stored says they have not chosen and leaves them the brand's default. */
export function writeTheme(choice: ThemeChoice, storage: Storage | undefined): void {
  storage?.setItem(THEME_KEY, choice);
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

let current: ThemeChoice = readTheme(browserStorage, typeof document === "undefined" ? undefined : document.documentElement);
const listeners = new Set<() => void>();

/** The reader's choice from now on: shown at once, and kept for their next visit where the browser lets it
 *  be. A browser that refuses storage still shows the choice until the page is left. */
export function setTheme(choice: ThemeChoice): void {
  current = choice;
  try {
    writeTheme(choice, browserStorage());
  } catch {
    // Kept for this page only; nothing else to do about a browser that will not store it.
  }
  if (typeof document !== "undefined") applyTheme(choice, document.documentElement);
  for (const listener of listeners) listener();
}

/** The reader's choice, or the theme the page opened in while they have made none. */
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
