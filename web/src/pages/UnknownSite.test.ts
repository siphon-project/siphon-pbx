import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";
import fixture from "../api/branding.fixture.json";
import { STOCK_BRAND, setBrand } from "../brand";
import { UnknownSite } from "./UnknownSite";

afterEach(() => {
  setBrand(STOCK_BRAND);
});

describe("a host that is no site", () => {
  it("is told nothing about the product, branded or not", () => {
    // Positive control: the page renders, and says what it is for.
    const stock = renderToStaticMarkup(createElement(UnknownSite, { host: "nowhere.test" }));
    expect(stock).toContain("Nothing is set up here");
    expect(stock).toContain("nowhere.test");

    setBrand(fixture.organisation_status.brand);
    const branded = renderToStaticMarkup(createElement(UnknownSite, { host: "nowhere.test" }));
    for (const markup of [stock, branded]) {
      expect(markup).not.toMatch(/siphon/i);
      expect(markup).not.toContain("PBX");
      expect(markup).not.toContain("Example Voice");
      expect(markup).not.toContain("wordmark");
      expect(markup).not.toContain("logo");
    }
  });
});
