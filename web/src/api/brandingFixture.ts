// The brand the Rust server emitted (`the_brand_is_the_shape_the_web_app_reads`), typed for the tests.
//
// JSON imports widen every string, so a kind or a corner preset reads as `string` rather than one of the
// values the app knows. Each is checked here against the app's own lists before it is typed as one, so a
// value the server sends that the app does not know fails the test that reads it rather than being cast
// past the compiler.

import fixture from "./branding.fixture.json";
import type { BrandAsset, BrandAssetKind, BrandDefaultTheme, BrandRadius, Branding, StatusBrand } from "./types";

export const ASSET_KINDS: BrandAssetKind[] = ["mark", "logo_light", "logo_dark", "favicon", "favicon_dark", "font_body", "font_display"];
export const RADII: BrandRadius[] = ["sharp", "default", "round"];
export const DEFAULT_THEMES: BrandDefaultTheme[] = ["system", "light", "dark"];
export const ASSET_TYPES: BrandAsset["content_type"][] = ["image/png", "image/webp", "image/svg+xml", "image/x-icon", "font/woff2"];

function known<T extends string>(value: string, known: readonly T[], what: string): T {
  const found = known.find((candidate) => candidate === value);
  if (found === undefined) throw new Error(`the server sent ${what} ${JSON.stringify(value)}, which the app does not know`);
  return found;
}

type StatusBrandJson = typeof fixture.organisation_status.brand;
type BrandingJson = typeof fixture.operator_branding;

export function statusBrandOf(value: StatusBrandJson): StatusBrand {
  return {
    ...value,
    assets: value.assets.map((kind) => known(kind, ASSET_KINDS, "the asset kind")),
    radius: known(value.radius, RADII, "the corner preset"),
  };
}

export function brandingOf(value: BrandingJson): Branding {
  const markType = known(value.mark.content_type, ["image/png", "image/webp", "image/svg+xml"] as const, "the mark type");
  return {
    ...value,
    mark: { ...value.mark, content_type: markType },
    assets: value.assets.map((asset) => ({
      ...asset,
      kind: known(asset.kind, ASSET_KINDS, "the asset kind"),
      content_type: known(asset.content_type, ASSET_TYPES, "the asset type"),
    })),
    radius: known(value.radius, RADII, "the corner preset"),
    default_theme: known(value.default_theme, DEFAULT_THEMES, "the default theme"),
    defaults: {
      ...value.defaults,
      radius: known(value.defaults.radius, RADII, "the corner preset"),
      default_theme: known(value.defaults.default_theme, DEFAULT_THEMES, "the default theme"),
    },
  };
}

/** The organisation's status brand and the operator's, as the app types them. */
export const organisationBrand = statusBrandOf(fixture.organisation_status.brand);
export const operatorBrand = statusBrandOf(fixture.operator_status.brand);
/** The operator's Branding page, as the app types it. */
export const operatorBranding = brandingOf(fixture.operator_branding);
export { fixture };
