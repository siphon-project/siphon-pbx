// The deployment's brand as the app holds it: read once from the status the app starts with, replaced when
// an operator saves the Branding page, and pushed onto the page's colour, corner and type tokens and title.
//
// The server writes the same tokens into index.html before any script runs, so the first paint is already
// branded; this keeps the running app in step with that without a reload.

import { useSyncExternalStore } from "react";
import { appUrl } from "./base";
import type { BrandAssetKind, BrandRadius, BrandSettings, Branding, StatusBrand } from "./api/types";

/** The stock brand, what an unbranded deployment shows. It matches the server's defaults. */
export const STOCK_BRAND: StatusBrand = {
  product_name: "SIPhon PBX",
  accent: "#e8541e",
  accent_dark: null,
  gradient_start: "#e8541e",
  gradient_end: "#e8541e",
  has_mark: false,
  assets: [],
  radius: "default",
  support_url: null,
  docs_url: null,
  revision: 0,
  show_release: true,
};

/** The radius tokens, in the order the stylesheet declares them. */
export const RADIUS_TOKENS = ["--radius-xs", "--radius-sm", "--radius-md", "--radius-lg"] as const;

/** Each corner preset's value for each of `RADIUS_TOKENS`: the server writes the same table into the page,
 *  and `default` is app.css's own. A circle (`--radius-round`) stays a circle in every one. */
export const RADIUS_PRESETS: Record<BrandRadius, readonly [string, string, string, string]> = {
  sharp: ["1px", "3px", "5px", "6px"],
  default: ["3px", "7px", "10px", "12px"],
  round: ["6px", "14px", "20px", "24px"],
};

/** The stock body typeface stack, as app.css declares `--sans`. */
export const STOCK_SANS = '"Inter", "Inter var", system-ui, -apple-system, "Segoe UI", Roboto, sans-serif';

/** The stock display stack, as app.css declares `--display`: the SIPhon brand's Space Grotesk, then the body face. */
export const STOCK_DISPLAY = '"Space Grotesk", var(--sans)';

/** The family names an uploaded body and display font are declared under, by the server and here. */
export const BODY_FAMILY = "Brand Body";
export const DISPLAY_FAMILY = "Brand Display";

/** Whether `value` is a colour the server takes: `#rrggbb`, nothing else. */
export function isHexColour(value: string): boolean {
  return /^#[0-9a-fA-F]{6}$/.test(value);
}

/** Whether the brand holds a file of `kind`. */
export function hasAsset(brand: Pick<StatusBrand, "assets">, kind: BrandAssetKind): boolean {
  return brand.assets.includes(kind);
}

/** Where the brand's file of `kind` is served, asked for by `revision` so a changed file is fetched anew. */
export function brandAssetUrl(kind: BrandAssetKind, revision: number): string {
  return appUrl(`/api/v1/brand/${kind}?r=${revision}`);
}

/** The custom properties a brand sets. app.css takes the theme's accent from them and derives the hover and
 *  soft accents and the tube, under `:root` and under any element marked with a theme, so a preview scoped to
 *  one element derives its own.
 *
 *  Without a dark accent, `--brand-accent-dark` is `initial`: the value CSS treats as unset, so the dark
 *  theme derives its accent from `--brand-accent`, rather than inheriting a dark accent from the page.
 *
 *  The corners and the typefaces are written out for every brand, the stock ones included, so a brand that
 *  goes back to them replaces what the server wrote into the page, and a preview shows its own. */
export function brandTokens(
  given: Pick<StatusBrand, "accent" | "accent_dark" | "gradient_start" | "gradient_end" | "radius" | "assets"> | undefined,
): Record<string, string> {
  // A status without a brand (an answer that was not the API's) shows the stock brand rather than failing the
  // whole app on a colour.
  const brand = given ?? STOCK_BRAND;
  const radius = RADIUS_PRESETS[brand.radius] ?? RADIUS_PRESETS.default;
  return {
    "--brand-accent": brand.accent,
    "--brand-accent-dark": brand.accent_dark ?? "initial",
    "--tube-start": brand.gradient_start,
    "--tube-end": brand.gradient_end,
    // Written out as well: index.html's inline style sets `--tube` itself, and an element's own style wins.
    "--tube": `linear-gradient(120deg, ${brand.gradient_start}, ${brand.gradient_end})`,
    ...Object.fromEntries(RADIUS_TOKENS.map((token, index) => [token, radius[index] ?? ""])),
    "--sans": hasAsset(brand, "font_body") ? `"${BODY_FAMILY}", ${STOCK_SANS}` : STOCK_SANS,
    "--display": hasAsset(brand, "font_display") ? `"${DISPLAY_FAMILY}", var(--sans)` : STOCK_DISPLAY,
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
    assets: branding.assets.map((asset) => asset.kind),
    radius: branding.radius,
    support_url: branding.support_url,
    docs_url: branding.docs_url,
    revision: branding.revision,
    show_release: branding.show_release,
  };
}

/** A link as the server reads it: empty is none. */
function linkOf(value: string | null | undefined): string | null {
  return value?.trim() ? value.trim() : null;
}

/** Only what an operator edits, out of what the Branding page reads. An empty dark accent or link is none,
 *  as the server reads it. */
export function settingsOf(branding: BrandSettings): BrandSettings {
  return {
    product_name: branding.product_name,
    accent: branding.accent,
    accent_dark: branding.accent_dark?.trim() ? branding.accent_dark : null,
    gradient_start: branding.gradient_start,
    gradient_end: branding.gradient_end,
    sip_product: branding.sip_product,
    show_release: branding.show_release,
    radius: branding.radius,
    default_theme: branding.default_theme,
    support_url: linkOf(branding.support_url),
    docs_url: linkOf(branding.docs_url),
  };
}

/** Whether the brand is the stock SIPhon one with nothing of its own to show: it takes the kit's mark and lockup. */
export function showsKitLockup(brand: Pick<StatusBrand, "product_name" | "assets">): boolean {
  return (
    brand.product_name === STOCK_BRAND.product_name &&
    !hasAsset(brand, "mark") &&
    !hasAsset(brand, "logo_light") &&
    !hasAsset(brand, "logo_dark")
  );
}

/** A product name split for the wordmark: the last word carries the tube, as "PBX" always has. */
export function wordmarkParts(name: string): { lead: string; tail: string } {
  const trimmed = name.trim();
  const space = trimmed.lastIndexOf(" ");
  if (space < 0) return { lead: "", tail: trimmed };
  return { lead: trimmed.slice(0, space + 1), tail: trimmed.slice(space + 1) };
}

/** The browser tab's title: the page's, then the product's, or the product's alone where a page has none. */
export function titleOf(page: string | undefined, product: string): string {
  return page?.trim() ? `${page.trim()} - ${product}` : product;
}

let current: StatusBrand = STOCK_BRAND;
let currentPage: string | undefined;
const listeners = new Set<() => void>();
/** The font files already added to the document, by URL, so a brand set again does not add them twice. */
const loadedFonts = new Set<string>();

/** Add the brand's fonts to the document, from our own origin, so a font uploaded since the page loaded
 *  shows without a reload. The page's own `@font-face` covers the first paint. */
function loadFonts(brand: StatusBrand): void {
  if (typeof document === "undefined" || typeof FontFace === "undefined" || !document.fonts) return;
  const fonts: [BrandAssetKind, string][] = [
    ["font_body", BODY_FAMILY],
    ["font_display", DISPLAY_FAMILY],
  ];
  for (const [kind, family] of fonts) {
    if (!hasAsset(brand, kind)) continue;
    const url = brandAssetUrl(kind, brand.revision);
    if (loadedFonts.has(url)) continue;
    loadedFonts.add(url);
    const face = new FontFace(family, `url("${url}") format("woff2")`, { weight: "100 900", style: "normal", display: "swap" });
    document.fonts.add(face);
    face.load().catch(() => {
      // A font that does not load leaves the stock face, which is what the stack falls back to anyway.
    });
  }
}

function applyToDocument(brand: StatusBrand): void {
  if (typeof document === "undefined") return;
  const style = document.documentElement.style;
  for (const [name, value] of Object.entries(brandTokens(brand))) style.setProperty(name, value);
  loadFonts(brand);
  document.title = titleOf(currentPage, brand.product_name);
}

/** The brand from now on, for every component that shows it, the tokens and the title. */
export function setBrand(given: StatusBrand | undefined): void {
  const brand = given ?? STOCK_BRAND;
  current = brand;
  applyToDocument(brand);
  for (const listener of listeners) listener();
}

/** The page being shown, for the tab's title; `undefined` when it has none. */
export function setPageTitle(page: string | undefined): void {
  currentPage = page;
  if (typeof document !== "undefined") document.title = titleOf(page, current.product_name);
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
