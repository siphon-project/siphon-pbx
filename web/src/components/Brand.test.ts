import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import { operatorBranding, organisationBrand } from "../api/brandingFixture";
import type { StatusBrand } from "../api/types";
import {
  RADIUS_PRESETS,
  STOCK_BRAND,
  STOCK_DISPLAY,
  STOCK_SANS,
  brandFrom,
  brandTokens,
  setBrand,
  setPageTitle,
  titleOf,
  wordmarkParts,
} from "../brand";
import { rules, tokensOf } from "../styles/css";
import { Brand } from "./Brand";
import { HelpLinks, helpLinks } from "./HelpLinks";

// The brand the Rust server emitted for a deployment with a mark (`the_brand_is_the_shape_the_web_app_reads`).
const branded: StatusBrand = organisationBrand;

const app = readFileSync(new URL("../styles/app.css", import.meta.url), "utf8");

afterEach(() => {
  setBrand(STOCK_BRAND);
  setPageTitle(undefined);
});

describe("the wordmark and logo tile", () => {
  it("show the SIPhon kit's lockup, light and reversed, when the deployment is unbranded", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: STOCK_BRAND }));
    expect(markup).toContain('<img class="logo-light" src="/brand/siphon-pbx.svg" alt="SIPhon /pbx"/>');
    expect(markup).toContain('<img class="logo-dark" src="/brand/siphon-pbx-reversed.svg" alt="SIPhon /pbx"/>');
    expect(markup).not.toContain("<svg");
    // A brand that only renames the product is not the kit's, so it gets the tile and its own wordmark.
    const renamed = renderToStaticMarkup(createElement(Brand, { brand: { ...STOCK_BRAND, product_name: "Example Voice" } }));
    expect(renamed).toContain('<div class="wordmark">Example <b>Voice</b></div>');
    expect(renamed).toContain("<svg");
    expect(renamed).not.toContain("siphon-pbx.svg");
  });

  it("show the brand's name and its own mark, asked for by revision, when it has one", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: branded }));
    expect(markup).toContain("Example <b>Voice</b>");
    expect(markup).toContain('<img src="/api/v1/brand/mark?r=2" alt=""/>');
    expect(markup).not.toContain("<svg");
    expect(markup).not.toContain("SIPhon");
  });

  it("follow the brand the app was given, with no brand passed", () => {
    expect(renderToStaticMarkup(createElement(Brand))).toContain("siphon-pbx.svg");
    setBrand(branded);
    expect(renderToStaticMarkup(createElement(Brand))).toContain("Example <b>Voice</b>");
  });

  it("carry a tag under the wordmark in a sidebar", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: branded, layout: "sidebar", tag: "operator" }));
    expect(markup).toContain('<div class="brand"><span class="logo has-mark">');
    expect(markup).toContain('<span class="tag">operator</span>');
  });
});

describe("a full logo", () => {
  const withLogo = (assets: StatusBrand["assets"]): StatusBrand => ({ ...branded, assets, revision: 5 });

  it("takes the place of the tile and the wordmark, named for a screen reader by the product", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: withLogo(["mark", "logo_light"]), layout: "sidebar", tag: "Office" }));
    expect(markup).toContain('<span class="logo-full"><img class="logo-light" src="/api/v1/brand/logo_light?r=5" alt="Example Voice"/></span>');
    expect(markup).not.toContain("logo has-mark");
    expect(markup).not.toContain("<b>Voice</b>");
    // The tag stays, under the logo.
    expect(markup).toContain('<div class="wordmark"><span class="tag">Office</span></div>');
  });

  it("shows the light one in both themes while there is no dark one", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: withLogo(["logo_light"]) }));
    expect(markup).not.toContain("themed");
    expect(markup).not.toContain("logo_dark");
  });

  it("carries both when there is a dark one, and the theme's tokens show one of them", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: withLogo(["logo_light", "logo_dark"]) }));
    expect(markup).toContain('<span class="logo-full themed"><img class="logo-light" src="/api/v1/brand/logo_light?r=5" alt="Example Voice"/><img class="logo-dark" src="/api/v1/brand/logo_dark?r=5" alt="Example Voice"/></span>');
    // Light: the light logo shows and the dark one does not; dark, for a reader who chose it and for one
    // whose system prefers it: the other way round.
    const light = tokensOf(app, ':root, [data-theme="light"]');
    expect([light.get("--logo-light-display"), light.get("--logo-dark-display")]).toEqual(["block", "none"]);
    for (const dark of [':root[data-theme="dark"], [data-theme="dark"]', ':root:not([data-theme="light"])']) {
      const tokens = tokensOf(app, dark);
      expect([tokens.get("--logo-light-display"), tokens.get("--logo-dark-display")]).toEqual(["none", "block"]);
    }
    // And the two images read those tokens, only when both are there.
    const display = (selector: string) =>
      rules(app)
        .find((rule) => rule.selector === selector)
        ?.declarations.find((declaration) => declaration.property === "display")?.value;
    expect(display(".logo-full.themed .logo-light")).toBe("var(--logo-light-display)");
    expect(display(".logo-full.themed .logo-dark")).toBe("var(--logo-dark-display)");
  });

  it("is not shown for a dark logo alone: the light one is the logo", () => {
    const markup = renderToStaticMarkup(createElement(Brand, { brand: withLogo(["mark", "logo_dark"]) }));
    expect(markup).not.toContain("logo-full");
    expect(markup).toContain("Example <b>Voice</b>");
  });
});

describe("a brand's parts", () => {
  it("puts the tube on the last word, or on the only one", () => {
    expect(wordmarkParts("SIPhon PBX")).toEqual({ lead: "SIPhon ", tail: "PBX" });
    expect(wordmarkParts("North Star Voice")).toEqual({ lead: "North Star ", tail: "Voice" });
    expect(wordmarkParts("Voice")).toEqual({ lead: "", tail: "Voice" });
  });

  it("sets the brand colours and the tube built from them, and unsets a dark accent it does not give", () => {
    expect(brandTokens({ ...branded, accent_dark: null, radius: "default", assets: [] })).toEqual({
      "--brand-accent": "#0f766e",
      "--brand-accent-dark": "initial",
      "--tube-start": "#14b8a6",
      "--tube-end": "#0f766e",
      "--tube": "linear-gradient(120deg, #14b8a6, #0f766e)",
      "--radius-xs": "3px",
      "--radius-sm": "7px",
      "--radius-md": "10px",
      "--radius-lg": "12px",
      "--sans": STOCK_SANS,
      "--display": STOCK_DISPLAY,
    });
    expect(brandTokens({ ...branded, accent_dark: "#5eead4" })["--brand-accent-dark"]).toBe("#5eead4");
  });

  it("sets the corners of its preset, the stock ones being the stylesheet's own", () => {
    const root = tokensOf(app, ":root");
    expect(RADIUS_PRESETS.default).toEqual([root.get("--radius-xs"), root.get("--radius-sm"), root.get("--radius-md"), root.get("--radius-lg")]);
    expect(brandTokens({ ...branded, radius: "round" })["--radius-md"]).toBe("20px");
    expect(brandTokens({ ...branded, radius: "sharp" })["--radius-xs"]).toBe("1px");
  });

  it("puts an uploaded font in front of the stock typefaces, the stock ones being the stylesheet's", () => {
    const root = tokensOf(app, ":root");
    expect(root.get("--sans")).toBe(STOCK_SANS);
    expect(root.get("--display")).toBe(STOCK_DISPLAY);
    const fonts = brandTokens({ ...branded, assets: ["font_body", "font_display"] });
    expect(fonts["--sans"]).toBe(`"Brand Body", ${STOCK_SANS}`);
    expect(fonts["--display"]).toBe('"Brand Display", var(--sans)');
    expect(brandTokens({ ...branded, assets: ["font_display"] })["--sans"]).toBe(STOCK_SANS);
  });

  it("sets headings, the top bar's title, a dialog's title and the wordmark in the display face", () => {
    const family = (selector: string) =>
      rules(app)
        .filter((rule) => rule.selector === selector)
        .flatMap((rule) => rule.declarations)
        .find((declaration) => declaration.property === "font-family")?.value;
    for (const selector of ["h1, h2, h3", ".topbar h1", ".modal h2", ".wordmark"]) {
      expect(family(selector), selector).toBe("var(--display)");
    }
  });

  it("is what the status says, read from what the Branding page answered", () => {
    expect(brandFrom(operatorBranding)).toEqual(branded);
  });
});

describe("the browser tab's title", () => {
  it("names the page, then the product", () => {
    expect(titleOf("Extensions", "Example Voice")).toBe("Extensions - Example Voice");
    expect(titleOf(undefined, "Example Voice")).toBe("Example Voice");
    expect(titleOf("  ", "Example Voice")).toBe("Example Voice");
  });
});

describe("the help links", () => {
  it("are the brand's support and documentation links, and nothing while it gives none", () => {
    expect(helpLinks(branded).map((link) => [link.label, link.href])).toEqual([
      ["Support", "mailto:help@example.com"],
      ["Documentation", "https://docs.example.com/pbx"],
    ]);
    expect(helpLinks({ support_url: null, docs_url: null })).toEqual([]);
    expect(renderToStaticMarkup(createElement(HelpLinks, { brand: STOCK_BRAND }))).toBe("");
  });

  it("open away from the app, in the sidebar and in the account menu", () => {
    const sidebar = renderToStaticMarkup(createElement(HelpLinks, { brand: branded }));
    expect(sidebar).toContain('<nav class="help-links" aria-label="Help">');
    expect(sidebar).toContain('href="mailto:help@example.com" target="_blank" rel="noopener noreferrer"');
    const menu = renderToStaticMarkup(createElement(HelpLinks, { brand: branded, variant: "menu" }));
    expect(menu).toContain('<a class="account-action" href="https://docs.example.com/pbx" target="_blank" rel="noopener noreferrer">');
  });

  it("follow the deployment's brand with none passed", () => {
    expect(renderToStaticMarkup(createElement(HelpLinks))).toBe("");
    setBrand(branded);
    expect(renderToStaticMarkup(createElement(HelpLinks))).toContain("Documentation");
  });
});
