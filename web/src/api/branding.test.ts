import { afterEach, describe, expect, it, vi } from "vitest";
import { ASSET_KINDS, ASSET_TYPES, DEFAULT_THEMES, RADII, fixture, operatorBrand, operatorBranding, organisationBrand } from "./brandingFixture";
import { api } from "./client";
import type { BrandAsset, BrandMark, BrandSettings, Branding, StatusBrand } from "./types";

// The fixture is what the Rust server emitted (`the_brand_is_the_shape_the_web_app_reads`). Each key list
// below is checked by the compiler against its type, in both directions: a key missing from the type or
// one the type does not have fails `npm run check`. The tests then hold the server's JSON to the same lists.
const statusBrandKeys = {
  product_name: true,
  accent: true,
  accent_dark: true,
  gradient_start: true,
  gradient_end: true,
  has_mark: true,
  assets: true,
  radius: true,
  support_url: true,
  docs_url: true,
  revision: true,
  show_release: true,
} satisfies Record<keyof StatusBrand, true>;
const settingsKeys = {
  product_name: true,
  accent: true,
  accent_dark: true,
  gradient_start: true,
  gradient_end: true,
  sip_product: true,
  show_release: true,
  radius: true,
  default_theme: true,
  support_url: true,
  docs_url: true,
} satisfies Record<keyof BrandSettings, true>;
const brandingKeys = {
  ...settingsKeys,
  mark: true,
  assets: true,
  revision: true,
  defaults: true,
} satisfies Record<keyof Branding, true>;
const markKeys = { content_type: true, sha256: true, bytes: true } satisfies Record<keyof BrandMark, true>;
const assetKeys = { kind: true, content_type: true, sha256: true, bytes: true } satisfies Record<keyof BrandAsset, true>;
const markTypes: BrandMark["content_type"][] = ["image/png", "image/webp", "image/svg+xml"];

const keys = (value: object) => Object.keys(value).sort();

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the brand as the server sends it", () => {
  it("is on the status of the operator address and of an organisation's hostname, in the shape the app reads", () => {
    for (const brand of [operatorBrand, organisationBrand] satisfies StatusBrand[]) {
      expect(keys(brand)).toEqual(keys(statusBrandKeys));
      expect(brand.assets).toEqual(["mark"]);
      expect(RADII).toContain(brand.radius);
      expect(brand.support_url).toBe("mailto:help@example.com");
      expect(brand.docs_url).toBe("https://docs.example.com/pbx");
      expect(brand.accent).toMatch(/^#[0-9a-f]{6}$/);
      expect(brand.accent_dark).toMatch(/^#[0-9a-f]{6}$/);
      expect(brand.gradient_start).toMatch(/^#[0-9a-f]{6}$/);
      expect(brand.gradient_end).toMatch(/^#[0-9a-f]{6}$/);
    }
    expect(fixture.operator_status.site).toBe("operator");
    expect(fixture.organisation_status.site).toBe("organisation");
  });

  it("is the operator's Branding page's shape, with the stock brand beside it", () => {
    const branding: Branding = operatorBranding;
    expect(keys(branding)).toEqual(keys(brandingKeys));
    const defaults: BrandSettings = branding.defaults;
    expect(keys(defaults)).toEqual(keys(settingsKeys));
    expect(defaults.product_name).toBe("SIPhon PBX");
    // The stock brand gives no dark accent: the dark theme derives one.
    expect(defaults.accent_dark).toBeNull();
    expect(branding.mark).not.toBeNull();
    expect(keys(branding.mark ?? {})).toEqual(keys(markKeys));
    expect(markTypes).toContain(branding.mark?.content_type);
    // Every file, the mark among them, with its kind and its type as read from its bytes.
    expect(branding.assets).toHaveLength(1);
    for (const asset of branding.assets) {
      expect(keys(asset)).toEqual(keys(assetKeys));
      expect(ASSET_KINDS).toContain(asset.kind);
      expect(ASSET_TYPES).toContain(asset.content_type);
    }
    expect(branding.assets[0]?.sha256).toBe(branding.mark?.sha256);
    // The stock brand has the stock corners, follows the system, and has no links.
    expect(defaults.radius).toBe("default");
    expect(defaults.default_theme).toBe("system");
    // The positive control: the brand the server stored defaults to light, as the test set it.
    expect(branding.default_theme).toBe("light");
    expect(DEFAULT_THEMES).toContain(branding.default_theme);
    expect(defaults.support_url).toBeNull();
    expect(defaults.docs_url).toBeNull();
    // The status says only whether there is a mark, at the same revision.
    expect(fixture.operator_status.brand.has_mark).toBe(true);
    expect(fixture.operator_status.brand.revision).toBe(branding.revision);
  });
});

describe("the branding calls", () => {
  it("sends a mark as its raw bytes, as a changing request", async () => {
    const fetch = vi.fn(
      async (_input: string, _init: RequestInit) =>
        new Response(JSON.stringify(fixture.operator_branding), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    const file = new Blob(["<svg/>"], { type: "image/svg+xml" });
    const answered = await api.operator.branding.setMark(file);
    expect(answered.revision).toBe(fixture.operator_branding.revision);
    expect(fetch).toHaveBeenCalledWith("/api/v1/operator/branding/mark", {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "image/svg+xml" },
      body: file,
      credentials: "same-origin",
    });
  });

  it("asks for the mark by the brand's revision, so a changed mark is fetched anew", () => {
    expect(api.brandMarkUrl(3)).toBe("/api/v1/brand/mark?r=3");
  });

  it("sends any other file to its kind's own path, and removes it there", async () => {
    const fetch = vi.fn(
      async (_input: string, _init: RequestInit) =>
        new Response(JSON.stringify(fixture.operator_branding), { status: 200 }),
    );
    vi.stubGlobal("fetch", fetch);
    const font = new Blob(["wOF2"]);
    await api.operator.branding.setAsset("font_body", font);
    expect(fetch).toHaveBeenCalledWith("/api/v1/operator/branding/assets/font_body", {
      method: "PUT",
      headers: { "X-Requested-With": "siphon-pbx", "Content-Type": "application/octet-stream" },
      body: font,
      credentials: "same-origin",
    });
    await api.operator.branding.clearAsset("logo_dark");
    expect(fetch).toHaveBeenLastCalledWith("/api/v1/operator/branding/assets/logo_dark", expect.objectContaining({ method: "DELETE" }));
  });
});
