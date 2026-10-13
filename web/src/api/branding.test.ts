import { afterEach, describe, expect, it, vi } from "vitest";
import fixture from "./branding.fixture.json";
import { api } from "./client";
import type { BrandMark, BrandSettings, Branding, StatusBrand } from "./types";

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
} satisfies Record<keyof BrandSettings, true>;
const brandingKeys = {
  ...settingsKeys,
  mark: true,
  revision: true,
  defaults: true,
} satisfies Record<keyof Branding, true>;
const markKeys = { content_type: true, sha256: true, bytes: true } satisfies Record<keyof BrandMark, true>;
const markTypes: BrandMark["content_type"][] = ["image/png", "image/webp", "image/svg+xml"];

const keys = (value: object) => Object.keys(value).sort();

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("the brand as the server sends it", () => {
  it("is on the status of the operator address and of an organisation's hostname, in the shape the app reads", () => {
    for (const status of [fixture.operator_status, fixture.organisation_status]) {
      const brand: StatusBrand = status.brand;
      expect(keys(brand)).toEqual(keys(statusBrandKeys));
      expect(brand.accent).toMatch(/^#[0-9a-f]{6}$/);
      expect(brand.accent_dark).toMatch(/^#[0-9a-f]{6}$/);
      expect(brand.gradient_start).toMatch(/^#[0-9a-f]{6}$/);
      expect(brand.gradient_end).toMatch(/^#[0-9a-f]{6}$/);
    }
    expect(fixture.operator_status.site).toBe("operator");
    expect(fixture.organisation_status.site).toBe("organisation");
  });

  it("is the operator's Branding page's shape, with the stock brand beside it", () => {
    const branding = fixture.operator_branding;
    expect(keys(branding)).toEqual(keys(brandingKeys));
    const defaults: BrandSettings = branding.defaults;
    expect(keys(defaults)).toEqual(keys(settingsKeys));
    expect(defaults.product_name).toBe("SIPhon PBX");
    // The stock brand gives no dark accent: the dark theme derives one.
    expect(defaults.accent_dark).toBeNull();
    expect(branding.mark).not.toBeNull();
    expect(keys(branding.mark)).toEqual(keys(markKeys));
    expect(markTypes).toContain(branding.mark.content_type);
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
});
