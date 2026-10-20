import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { operatorBranding } from "../api/brandingFixture";
import type { BrandAsset, Branding } from "../api/types";
import { settingsOf } from "../brand";
import {
  ASSET_FIELDS,
  BrandingForm,
  DEFAULT_THEME_CHOICES,
  DEFAULT_THEME_NOTE,
  FONT_NOTE,
  SIP_PRODUCT_NOTE,
  previewOf,
} from "./Branding";

// What the Rust server answered the operator's GET with (`the_brand_is_the_shape_the_web_app_reads`).
const stored: Branding = operatorBranding;

/** A stored file of `kind`, as the server describes one. */
function asset(kind: BrandAsset["kind"], content_type: BrandAsset["content_type"]): BrandAsset {
  return { kind, content_type, sha256: "0".repeat(64), bytes: 2048 };
}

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
    expect(SIP_PRODUCT_NOTE).toBe("Phones and carriers see this from the next deploy, with no telephony restart.");
    expect(form(stored)).toContain(SIP_PRODUCT_NOTE);
  });

  it("offers to remove a stored mark, and only then", () => {
    expect(form(stored)).toContain(">Remove</button>");
    expect(form(stored)).toContain(">Replace</button>");
    expect(form(stored).match(/>Remove<\/button>/g)).toHaveLength(1);
    const unmarked = form({ ...stored, mark: null, assets: [] });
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

describe("the images and fonts", () => {
  it("offers an upload for every kind of file, saying what each takes", () => {
    const markup = form(stored);
    expect(ASSET_FIELDS.map((field) => field.kind)).toEqual([
      "mark",
      "logo_light",
      "logo_dark",
      "favicon",
      "favicon_dark",
      "font_body",
      "font_display",
    ]);
    for (const field of ASSET_FIELDS) {
      expect(markup).toContain(`aria-label="${field.label} file"`);
    }
    // One stored (the mark), six to upload.
    expect(markup.match(/>Upload<\/button>/g)).toHaveLength(6);
    expect(markup).toContain('accept="image/x-icon,image/vnd.microsoft.icon,image/png,image/svg+xml,.ico"');
    expect(markup).toContain('accept="font/woff2,.woff2"');
  });

  it("asks for a variable WOFF2 font and says whose the licence is", () => {
    expect(FONT_NOTE).toContain("variable font is recommended");
    expect(FONT_NOTE).toContain("You are responsible for the font's licence");
    expect(form(stored)).toContain("You are responsible for the font&#x27;s licence");
  });

  it("shows a stored image as it is and a stored font by its type and size", () => {
    const markup = form({ ...stored, assets: [...stored.assets, asset("logo_light", "image/png"), asset("font_body", "font/woff2")] });
    expect(markup).toContain('<img class="asset-preview" src="/api/v1/brand/logo_light?r=2" alt=""/>');
    expect(markup).not.toContain("/api/v1/brand/font_body?r=2\" alt");
    expect(markup).toContain("font/woff2, 2.0 KiB");
    expect(markup.match(/>Remove<\/button>/g)).toHaveLength(3);
  });
});

describe("the default theme", () => {
  /** The default theme picker's markup alone, so a Light or Dark elsewhere on the page cannot answer for it. */
  function picker(markup: string): string {
    return markup.match(/<div class="seg" role="radiogroup" aria-label="Default theme">(.*?)<\/div>/)?.[1] ?? "";
  }

  it("offers system, light and dark with the stored one chosen, and says whom it leaves alone", () => {
    const markup = form(stored);
    expect(DEFAULT_THEME_CHOICES.map((choice) => choice.value)).toEqual(["system", "light", "dark"]);
    // The server stored light (the fixture's brand sets it).
    expect(picker(markup)).toMatch(/aria-checked="true" class="on">Light<\/button>/);
    expect(picker(markup)).toMatch(/aria-checked="false">System<\/button>/);
    expect(markup).toContain(DEFAULT_THEME_NOTE);
    // The positive control: a brand stored at dark has dark chosen and light not.
    const dark = picker(form({ ...stored, default_theme: "dark" }));
    expect(dark).toMatch(/aria-checked="true" class="on">Dark<\/button>/);
    expect(dark).toMatch(/aria-checked="false">Light<\/button>/);
  });

  it("is saved with the rest of the settings, and the stock brand's is the system's", () => {
    expect(settingsOf({ ...stored, default_theme: "dark" }).default_theme).toBe("dark");
    expect(stored.defaults.default_theme).toBe("system");
  });
});

describe("the corners and the links", () => {
  it("offers the three corner presets with the stored one chosen", () => {
    const markup = form(stored);
    expect(markup).toContain('aria-label="Corners"');
    expect(markup).toMatch(/role="radio" aria-checked="true" class="on">Round<\/button>/);
    expect(markup).toMatch(/role="radio" aria-checked="false">Sharp<\/button>/);
  });

  it("shows the stored links, and saves an emptied one as none", () => {
    const markup = form(stored);
    expect(markup).toContain('value="mailto:help@example.com"');
    expect(markup).toContain('value="https://docs.example.com/pbx"');
    expect(settingsOf({ ...stored, support_url: "  " }).support_url).toBeNull();
    expect(settingsOf({ ...stored, docs_url: " https://docs.example.com " }).docs_url).toBe("https://docs.example.com");
  });
});

describe("the preview of the files, corners and fonts", () => {
  it("shows the full logo in place of the tile and name once there is one", () => {
    const markup = form({ ...stored, assets: [...stored.assets, asset("logo_light", "image/svg+xml"), asset("logo_dark", "image/png")] });
    expect(markup).toContain('<span class="logo-full themed"><img class="logo-light" src="/api/v1/brand/logo_light?r=2" alt="Example Voice"/>');
    expect(markup).toContain('<img class="logo-dark" src="/api/v1/brand/logo_dark?r=2" alt="Example Voice"/>');
  });

  it("sets the chosen corners and the uploaded fonts on the preview alone", () => {
    const markup = form({ ...stored, assets: [...stored.assets, asset("font_body", "font/woff2"), asset("font_display", "font/woff2")] });
    const preview = markup.match(/class="card panel stack brand-preview" data-theme="light" style="([^"]*)"/)?.[1] ?? "";
    expect(preview).toContain("--radius-xs:6px;--radius-sm:14px;--radius-md:20px;--radius-lg:24px");
    expect(preview).toContain("--sans:&quot;Brand Body&quot;, &quot;Inter&quot;");
    expect(preview).toContain("--display:&quot;Brand Display&quot;, var(--sans)");
    // A preset not saved yet shows at once.
    expect(previewOf({ ...settingsOf(stored), radius: "sharp" }, stored).radius).toBe("sharp");
  });
});
