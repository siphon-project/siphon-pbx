// The deployment's brand as the app holds it: read once from the status the app starts with, replaced when
// an operator saves the Branding page, and pushed onto the page's colour tokens and title.
//
// The server writes the same colours into index.html before any script runs, so the first paint is already
// branded; this keeps the running app in step with that without a reload.

import { useSyncExternalStore } from "react";
import type { BrandSettings, Branding, StatusBrand } from "./api/types";

/** The stock brand, what an unbranded deployment shows. It matches the server's defaults. */
export const STOCK_BRAND: StatusBrand = {
  product_name: "SIPhon PBX",
  accent: "#4f46e5",
  accent_dark: null,
  gradient_start: "#0ea5e9",
  gradient_end: "#6366f1",
  has_mark: false,
  revision: 0,
  show_release: true,
};

/** Whether `value` is a colour the server takes: `#rrggbb`, nothing else. */
export function isHexColour(value: string): boolean {
  return /^#[0-9a-fA-F]{6}$/.test(value);
}

/** The custom properties a brand sets. app.css takes the theme's accent from them and derives the hover and
 *  soft accents and the tube, under `:root` and under any element marked with a theme, so a preview scoped to
 *  one element derives its own.
 *
 *  Without a dark accent, `--brand-accent-dark` is `initial`: the value CSS treats as unset, so the dark
 *  theme derives its accent from `--brand-accent`, rather than inheriting a dark accent from the page. */
export function brandTokens(brand: Pick<StatusBrand, "accent" | "accent_dark" | "gradient_start" | "gradient_end">): Record<string, string> {
  return {
    "--brand-accent": brand.accent,
    "--brand-accent-dark": brand.accent_dark ?? "initial",
    "--tube-start": brand.gradient_start,
    "--tube-end": brand.gradient_end,
    // Written out as well: index.html's inline style sets `--tube` itself, and an element's own style wins.
    "--tube": `linear-gradient(120deg, ${brand.gradient_start}, ${brand.gradient_end})`,
  };
}

/** The brand the status reports, from what the Branding page reads or saves. */
export function brandFrom(branding: Branding): StatusBrand {
  return {
    product_name: branding.product_name,
    accent: branding.accent,
    accent_dark: branding.accent_dark,
    gradient_start: branding.gradient_start,
    gradient_end: branding.gradient_end,
    has_mark: branding.mark !== null,
    revision: branding.revision,
    show_release: branding.show_release,
  };
}

/** Only what an operator edits, out of what the Branding page reads. An empty dark accent is none, as the
 *  server reads it. */
export function settingsOf(branding: BrandSettings): BrandSettings {
  return {
    product_name: branding.product_name,
    accent: branding.accent,
    accent_dark: branding.accent_dark?.trim() ? branding.accent_dark : null,
    gradient_start: branding.gradient_start,
    gradient_end: branding.gradient_end,
    sip_product: branding.sip_product,
    show_release: branding.show_release,
  };
}

/** A product name split for the wordmark: the last word carries the tube, as "PBX" always has. */
export function wordmarkParts(name: string): { lead: string; tail: string } {
  const trimmed = name.trim();
  const space = trimmed.lastIndexOf(" ");
  if (space < 0) return { lead: "", tail: trimmed };
  return { lead: trimmed.slice(0, space + 1), tail: trimmed.slice(space + 1) };
}

let current: StatusBrand = STOCK_BRAND;
const listeners = new Set<() => void>();

function applyToDocument(brand: StatusBrand): void {
  if (typeof document === "undefined") return;
  const style = document.documentElement.style;
  for (const [name, value] of Object.entries(brandTokens(brand))) style.setProperty(name, value);
  document.title = brand.product_name;
}

/** The brand from now on, for every component that shows it, the colour tokens and the title. */
export function setBrand(brand: StatusBrand): void {
  current = brand;
  applyToDocument(brand);
  for (const listener of listeners) listener();
}

/** The deployment's brand. */
export function useBrand(): StatusBrand {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => current,
    () => current,
  );
}
