import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { THEME_KEY, THEMES, applyTheme, readTheme, themeFrom, writeTheme, type ThemeChoice } from "./theme";

const script = readFileSync(new URL("../public/theme.js", import.meta.url), "utf8");
const page = readFileSync(new URL("../index.html", import.meta.url), "utf8");
const stylesheet = readFileSync(new URL("./styles/app.css", import.meta.url), "utf8");

/** An element that records its attributes, holding `initial` as its theme the way the server wrote it. */
function element(initial?: string) {
  const attributes = new Map<string, string>();
  if (initial !== undefined) attributes.set("data-theme", initial);
  return {
    attributes,
    getAttribute: (name: string) => attributes.get(name) ?? null,
    setAttribute: (name: string, value: string) => void attributes.set(name, value),
    removeAttribute: (name: string) => void attributes.delete(name),
  };
}

/** Storage holding `value` under the theme key, or one that throws on every call. */
function storage(value: string | null | "throws"): Storage {
  const fail = () => {
    throw new Error("storage is blocked");
  };
  return {
    getItem: (key: string) => (value === "throws" ? fail() : key === THEME_KEY ? value : null),
    setItem: fail,
    removeItem: fail,
    clear: fail,
    key: () => null,
    length: 0,
  } as Storage;
}

/** Storage that keeps what it is given, as a browser's does. */
function memory(): Storage & { held: Map<string, string> } {
  const held = new Map<string, string>();
  return {
    held,
    getItem: (key: string) => held.get(key) ?? null,
    setItem: (key: string, value: string) => void held.set(key, value),
    removeItem: (key: string) => void held.delete(key),
    clear: () => held.clear(),
    key: () => null,
    length: 0,
  } as Storage & { held: Map<string, string> };
}

/** What public/theme.js marks <html> with, run as the browser runs it, with `stored` in storage and the
 *  page opened as the server wrote it: with the brand's default theme on <html>, or none. */
function runScript(stored: string | null | "throws" | Storage, initial?: string): Map<string, string> {
  const root = element(initial);
  const window = { localStorage: typeof stored === "object" && stored !== null ? stored : storage(stored) };
  const document = { documentElement: root };
  new Function("window", "document", script)(window, document);
  return root.attributes;
}

/** Which theme the stylesheet shows for a page marked `attributes`, on a system that prefers `system`:
 *  app.css's own rules, a mark winning over the system and no mark following it. */
function shown(attributes: Map<string, string>, system: "light" | "dark"): "light" | "dark" {
  const mark = attributes.get("data-theme");
  return mark === "light" || mark === "dark" ? mark : system;
}

describe("the reader's theme", () => {
  it("reads the stored choice, System included, and survives storage that throws", () => {
    expect(readTheme(() => storage("dark"))).toBe("dark");
    expect(readTheme(() => storage("light"))).toBe("light");
    expect(readTheme(() => storage("system"))).toBe("system");
    expect(readTheme(() => storage(null))).toBe("system");
    expect(readTheme(() => storage("purple"))).toBe("system");
    expect(readTheme(() => storage("throws"))).toBe("system");
    expect(readTheme(() => undefined)).toBe("system");
    expect(themeFrom("system")).toBe("system");
  });

  it("is the theme the page opened in while nothing is stored, and the stored one beside it", () => {
    // A brand defaulting to light, and a reader who has not chosen: light, which the menu then shows.
    expect(readTheme(() => storage(null), element("light"))).toBe("light");
    expect(readTheme(() => storage("throws"), element("dark"))).toBe("dark");
    expect(readTheme(() => storage("purple"), element("light"))).toBe("light");
    // The positive control: any stored choice wins over the brand's default, System among them.
    expect(readTheme(() => storage("dark"), element("light"))).toBe("dark");
    expect(readTheme(() => storage("system"), element("light"))).toBe("system");
    // And a page opened with no default is the system's.
    expect(readTheme(() => storage(null), element())).toBe("system");
  });

  it("marks the page for light and dark and clears the mark for the system's", () => {
    const root = element();
    applyTheme("dark", root);
    expect(root.attributes.get("data-theme")).toBe("dark");
    applyTheme("light", root);
    expect(root.attributes.get("data-theme")).toBe("light");
    applyTheme("system", root);
    expect(root.attributes.has("data-theme")).toBe(false);
  });

  it("stores every choice, System as itself rather than as nothing", () => {
    for (const choice of ["light", "dark", "system"] as const) {
      const kept = memory();
      writeTheme(choice, kept);
      expect(kept.held.get(THEME_KEY)).toBe(choice);
    }
    // Nothing to store in, nothing thrown.
    expect(() => writeTheme("dark", undefined)).not.toThrow();
  });

  it("offers system, light and dark, in that order", () => {
    expect(THEMES.map((theme): ThemeChoice => theme.value)).toEqual(["system", "light", "dark"]);
  });
});

describe("the script that sets the theme before the page paints", () => {
  it("marks the page exactly as the app would for every stored value and every default the server wrote", () => {
    for (const initial of [undefined, "light", "dark"]) {
      for (const stored of ["light", "dark", "system", null, "purple", "throws"] as const) {
        const root = element();
        applyTheme(
          readTheme(() => storage(stored), element(initial)),
          root,
        );
        expect(runScript(stored, initial), `stored ${String(stored)}, default ${String(initial)}`).toEqual(root.attributes);
      }
    }
    // Positive control: a stored choice really does mark the page.
    expect(runScript("dark").get("data-theme")).toBe("dark");
  });

  it("opens a brand defaulting to light in light for a reader on a dark system who has not chosen", () => {
    const marked = runScript(null, "light");
    expect(marked.get("data-theme")).toBe("light");
    expect(shown(marked, "dark")).toBe("light");
    // The positive control: the same reader on a brand with no default follows their dark system.
    expect(shown(runScript(null), "dark")).toBe("dark");
    // Blocked storage leaves the brand's default too.
    expect(shown(runScript("throws", "light"), "dark")).toBe("light");
  });

  it("keeps a reader who picked dark in dark, and one who picks System on their system", () => {
    expect(shown(runScript("dark", "light"), "light")).toBe("dark");
    // Picking System in the menu stores it, and the next page follows the system, not the brand.
    const kept = memory();
    writeTheme("system", kept);
    const marked = runScript(kept, "light");
    expect(marked.has("data-theme")).toBe(false);
    expect(shown(marked, "dark")).toBe("dark");
    expect(shown(marked, "light")).toBe("light");
  });

  it("is loaded from the page's own origin in its head, before the app, as a classic script", () => {
    const head = page.slice(0, page.indexOf("</head>"));
    expect(head).toContain('<script src="/theme.js"></script>');
    expect(page.indexOf("/theme.js")).toBeLessThan(page.indexOf("/src/main.tsx"));
    expect(head).toContain('<meta name="color-scheme" content="light dark" />');
  });

  it("relies on a light mark turning off the system's dark theme in the stylesheet", () => {
    // What `shown` models: the dark theme for the system applies only to a root not marked light.
    expect(stylesheet).toContain(':root:not([data-theme="light"])');
    expect(stylesheet).toContain('@media (prefers-color-scheme: dark)');
  });
});
