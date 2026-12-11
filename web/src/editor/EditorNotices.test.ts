// jsdom cannot compute layout, so this asserts structure (where the banner sits in the markup) and the CSS
// that governs placement (the grid areas in editor.css), not pixels.

import { readFileSync } from "node:fs";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ViewInfo } from "../api/types";
import { ViewBanner } from "../components/ViewBanner";
import { EditorNotices } from "./EditorNotices";

const editorCss = readFileSync(new URL("../styles/editor.css", import.meta.url), "utf8");
const appCss = readFileSync(new URL("../styles/app.css", import.meta.url), "utf8");

const viewing: ViewInfo = { operator: "Robin Hale", expires_at: "2099-01-01T00:00:00Z" };
const banner = createElement(ViewBanner, { viewing, organisation: "Example Office", onLeave: () => {} });

/** The editor as FlowEditor lays it out: head, notices, then the palette, canvas and inspector. */
function editor(withBanner: boolean): string {
  return renderToStaticMarkup(
    createElement(
      "div",
      { className: "editor" },
      createElement("header", { className: "editor-head" }),
      createElement(EditorNotices, { banner: withBanner ? banner : null }),
      createElement("aside", { className: "palette" }, createElement("button", { className: "palette-item" }, "Answer"), createElement("button", { className: "palette-item" }, "Hang up")),
      createElement("div", { className: "canvas" }),
      createElement("aside", { className: "inspector" }),
    ),
  );
}

function block(css: string, selector: string): string {
  const start = css.indexOf(`${selector} {`);
  expect(start, `${selector} rule`).toBeGreaterThanOrEqual(0);
  return css.slice(start, css.indexOf("}", start));
}

function areas(selector: string): string[][] {
  const rule = block(editorCss, selector);
  return [...rule.matchAll(/"([^"]+)"/g)].map((match) => (match[1] ?? "").trim().split(/\s+/));
}

describe("the operator banner in the flow editor", () => {
  it("still shows the org, the operator, the countdown and Leave", () => {
    const html = editor(true);
    for (const text of ["Example Office", "Robin Hale", "min left", "Leave", "acting as"]) expect(html).toContain(text);
  });

  it("is a sibling after the head and before the palette, never inside it", () => {
    const html = editor(true);
    const paletteStart = html.indexOf('<aside class="palette"');
    const paletteEnd = html.indexOf("</aside>", paletteStart);
    const bannerAt = html.indexOf('class="view-banner"');
    expect(html.indexOf("</header>")).toBeLessThan(html.indexOf('class="editor-notices"'));
    expect(bannerAt).toBeGreaterThan(html.indexOf('class="editor-notices"'));
    expect(bannerAt).toBeLessThan(paletteStart);
    expect(bannerAt > paletteStart && bannerAt < paletteEnd).toBe(false);
  });

  it("leaves the palette with every one of its blocks", () => {
    const html = editor(true);
    const palette = html.slice(html.indexOf('<aside class="palette"'), html.indexOf("</aside>"));
    expect(palette).toContain("Answer");
    expect(palette).toContain("Hang up");
    expect(palette).not.toContain("view-banner");
  });

  it("renders no row at all without a banner (positive control for the placement checks)", () => {
    expect(editor(false)).not.toContain("editor-notices");
  });

  it.each([".editor", ".editor.simulating"])("gives %s a full-width notices row above the body", (selector) => {
    const rows = areas(selector);
    const notices = rows.findIndex((row) => row.includes("notices"));
    const body = rows.findIndex((row) => row.includes("palette"));
    expect(rows[notices]).toEqual(["notices", "notices", "notices"]);
    expect(notices).toBeGreaterThan(0);
    expect(notices).toBeLessThan(body);
    expect(rows[0]).toEqual(["head", "head", "head"]);
  });

  it("sizes the notices row to its content, so no banner means no height", () => {
    expect(block(editorCss, ".editor")).toContain("56px auto minmax(0, 1fr)");
    expect(block(editorCss, ".editor.simulating")).toContain("56px auto minmax(0, 1fr) 232px");
    expect(block(editorCss, ".editor-notices")).toContain("grid-area: notices");
  });

  it("lets the banner wrap on a narrow window instead of squeezing the text", () => {
    const narrow = appCss.slice(appCss.indexOf("@media (max-width: 640px)", appCss.indexOf(".view-banner {")));
    expect(narrow).toContain("flex-wrap: wrap");
    expect(block(appCss, ".view-banner-text")).toContain("min-width: 0");
    expect(block(appCss, ".view-banner-left")).toContain("flex: none");
  });
});
