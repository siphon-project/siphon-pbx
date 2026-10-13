import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/branding.fixture.json";
import type { Branding } from "../api/types";
import { BrandingForm, SIP_PRODUCT_NOTE, previewOf } from "./Branding";

// What the Rust server answered the operator's GET with (`the_brand_is_the_shape_the_web_app_reads`).
const stored = fixture.operator_branding as Branding;

function form(branding: Branding): string {
  return renderToStaticMarkup(createElement(BrandingForm, { stored: branding, release: "1.2.3", onStored: () => undefined }));
}

describe("the Branding page", () => {
  it("shows every stored value in its field", () => {
    const markup = form(stored);
    expect(markup).toContain('value="Example Voice"');
    expect(markup).toContain('value="#0f766e"');
    expect(markup).toContain('value="#14b8a6"');
    expect(markup).toContain('value="Example-Voice/1.0 (office)"');
    // The release is hidden from organisations, so the switch is off.
    expect(markup).toContain('aria-label="Show the release to organisations" class="switch"');
  });

  it("says when phones and carriers see a new SIP product", () => {
    expect(SIP_PRODUCT_NOTE).toBe("Phones and carriers see this from the next telephony restart (any deploy).");
    expect(form(stored)).toContain(SIP_PRODUCT_NOTE);
  });

  it("offers to remove a stored mark, and only then", () => {
    expect(form(stored)).toContain(">Remove</button>");
    expect(form(stored)).toContain(">Replace</button>");
    const unmarked = form({ ...stored, mark: null });
    expect(unmarked).not.toContain(">Remove</button>");
    expect(unmarked).toContain(">Upload</button>");
  });

  it("previews the brand in its own colours, with its mark and without the release", () => {
    const markup = form(stored);
    expect(markup).toContain('class="card panel stack brand-scope" style="--accent:#0f766e;--tube-start:#14b8a6;--tube-end:#0f766e;');
    expect(markup).toContain('<img src="/api/v1/brand/mark?r=2" alt=""/>');
    expect(markup).toContain("Example <b>Voice</b>");
    expect(markup).not.toContain("Example Voice 1.2.3");
    // With the release shown, the preview's sidebar foot carries it.
    expect(form({ ...stored, show_release: true })).toContain("<span>Example Voice 1.2.3</span>");
  });

  it("can go back to the stock brand, and not when it is already there", () => {
    expect(form(stored)).toMatch(/<button class="btn" type="button" title="[^"]*">Reset to default<\/button>/);
    expect(form({ ...stored, ...stored.defaults })).toMatch(/<button class="btn" type="button" disabled="" title="[^"]*">Reset to default<\/button>/);
  });
});

describe("the preview", () => {
  it("keeps the saved colour while a typed one is not a colour yet, and the saved name while the field is empty", () => {
    const preview = previewOf({ ...stored, accent: "#0f7", product_name: "  " }, stored);
    expect(preview.accent).toBe("#0f766e");
    expect(preview.product_name).toBe("Example Voice");
    expect(previewOf({ ...stored, accent: "#123456" }, stored).accent).toBe("#123456");
  });
});
