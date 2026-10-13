import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import fixture from "../api/branding.fixture.json";
import type { Branding } from "../api/types";
import { settingsOf } from "../brand";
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
    expect(markup).toContain(
      'class="card panel stack brand-preview" data-theme="light" style="--brand-accent:#0f766e;--brand-accent-dark:#5eead4;--tube-start:#14b8a6;--tube-end:#0f766e;',
    );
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

describe("the dark accent", () => {
  it("is a field of its own, empty while the theme derives it", () => {
    expect(form(stored)).toContain('aria-label="Accent in the dark theme" maxLength="7" spellCheck="false" placeholder="Derived" value="#5eead4"');
    expect(form(stored)).toContain(">Clear</button>");
    const derived = form({ ...stored, accent_dark: null });
    expect(derived).toContain('placeholder="Derived" value=""');
    expect(derived).not.toContain(">Clear</button>");
  });

  it("is unset in the preview while it is empty, so the preview derives its own rather than the page's", () => {
    expect(previewOf({ ...stored, accent_dark: "" }, stored).accent_dark).toBeNull();
    expect(form({ ...stored, accent_dark: null })).toContain("--brand-accent-dark:initial;");
    // Half typed keeps the saved one; a whole colour is shown.
    expect(previewOf({ ...stored, accent_dark: "#a5b" }, stored).accent_dark).toBe("#5eead4");
    expect(previewOf({ ...stored, accent_dark: "#a5b4fc" }, stored).accent_dark).toBe("#a5b4fc");
  });

  it("is saved as none when it is emptied", () => {
    expect(settingsOf({ ...stored, accent_dark: "" }).accent_dark).toBeNull();
    expect(settingsOf({ ...stored, accent_dark: "#a5b4fc" }).accent_dark).toBe("#a5b4fc");
  });
});

describe("the preview", () => {
  it("shows the brand in the light theme, and offers the dark one", () => {
    const markup = form(stored);
    expect(markup).toContain('data-theme="light"');
    expect(markup).toContain('aria-label="Preview theme"');
    expect(markup).toMatch(/role="radio" aria-checked="false"[^>]*>.*Dark<\/button>/);
  });

  it("keeps the saved colour while a typed one is not a colour yet, and the saved name while the field is empty", () => {
    const preview = previewOf({ ...stored, accent: "#0f7", product_name: "  " }, stored);
    expect(preview.accent).toBe("#0f766e");
    expect(preview.product_name).toBe("Example Voice");
    expect(previewOf({ ...stored, accent: "#123456" }, stored).accent).toBe("#123456");
  });
});
