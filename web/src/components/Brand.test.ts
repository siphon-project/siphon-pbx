import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import fixture from "../api/branding.fixture.json";
import type { StatusBrand } from "../api/types";
import { STOCK_BRAND, brandFrom, brandTokens, setBrand, wordmarkParts } from "../brand";
import { Brand } from "./Brand";

// The brand the Rust server emitted for a deployment with a mark (`the_brand_is_the_shape_the_web_app_reads`).
const branded: StatusBrand = fixture.organisation_status.brand;

afterEach(() => {
  setBrand(STOCK_BRAND);
});

describe("the wordmark and logo tile", () => {
  it("show the stock name and the stock arch when the deployment is unbranded", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: STOCK_BRAND }));
    // Exactly what every page carried before brands existed.
    expect(markup).toContain('<div class="wordmark">SIPhon <b>PBX</b></div>');
    expect(markup).toContain("<svg");
    expect(markup).not.toContain("<img");
  });

  it("show the brand's name and its own mark, asked for by revision, when it has one", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: branded }));
    expect(markup).toContain("Example <b>Voice</b>");
    expect(markup).toContain('<img src="/api/v1/brand/mark?r=2" alt=""/>');
    expect(markup).not.toContain("<svg");
    expect(markup).not.toContain("SIPhon");
  });

  it("follow the brand the app was given, with no brand passed", () => {
    expect(renderToStaticMarkup(createElement(Brand))).toContain("SIPhon <b>PBX</b>");
    setBrand(branded);
    expect(renderToStaticMarkup(createElement(Brand))).toContain("Example <b>Voice</b>");
  });

  it("carry a tag under the wordmark in a sidebar", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: branded, layout: "sidebar", tag: "operator" }));
    expect(markup).toContain('<div class="brand"><span class="logo has-mark">');
    expect(markup).toContain('<span class="tag">operator</span>');
  });
});

describe("a brand's parts", () => {
  it("puts the tube on the last word, or on the only one", () => {
    expect(wordmarkParts("SIPhon PBX")).toEqual({ lead: "SIPhon ", tail: "PBX" });
    expect(wordmarkParts("North Star Voice")).toEqual({ lead: "North Star ", tail: "Voice" });
    expect(wordmarkParts("Voice")).toEqual({ lead: "", tail: "Voice" });
  });

  it("sets the brand colours and the tube built from them, and unsets a dark accent it does not give", () => {
    expect(brandTokens({ ...branded, accent_dark: null })).toEqual({
      "--brand-accent": "#0f766e",
      "--brand-accent-dark": "initial",
      "--tube-start": "#14b8a6",
      "--tube-end": "#0f766e",
      "--tube": "linear-gradient(120deg, #14b8a6, #0f766e)",
    });
    expect(brandTokens({ ...branded, accent_dark: "#5eead4" })["--brand-accent-dark"]).toBe("#5eead4");
  });

  it("is what the status says, read from what the Branding page answered", () => {
    expect(brandFrom(fixture.operator_branding as Parameters<typeof brandFrom>[0])).toEqual(fixture.operator_status.brand);
  });
});
