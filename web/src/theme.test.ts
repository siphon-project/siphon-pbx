import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { THEME_KEY, THEMES, applyTheme, readTheme, themeFrom, type ThemeChoice } from "./theme";

const script = readFileSync(new URL("../public/theme.js", import.meta.url), "utf8");
const page = readFileSync(new URL("../index.html", import.meta.url), "utf8");

/** An element that records its attributes. */
function element() {
  const attributes = new Map<string, string>();
  return {
    attributes,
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

/** What public/theme.js marks <html> with, run as the browser runs it, with `stored` in storage. */
function runScript(stored: string | null | "throws"): Map<string, string> {
  const root = element();
  const window = { localStorage: storage(stored) };
  const document = { documentElement: root };
  new Function("window", "document", script)(window, document);
  return root.attributes;
}

describe("the reader's theme", () => {
  it("reads the system's choice unless light or dark was stored, and survives storage that throws", () => {
    expect(readTheme(() => storage("dark"))).toBe("dark");
    expect(readTheme(() => storage("light"))).toBe("light");
    expect(readTheme(() => storage(null))).toBe("system");
    expect(readTheme(() => storage("purple"))).toBe("system");
    expect(readTheme(() => storage("throws"))).toBe("system");
    expect(readTheme(() => undefined)).toBe("system");
    expect(themeFrom("system")).toBe("system");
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

  it("offers system, light and dark, in that order", () => {
    expect(THEMES.map((theme): ThemeChoice => theme.value)).toEqual(["system", "light", "dark"]);
  });
});

describe("the script that sets the theme before the page paints", () => {
  it("marks the page exactly as the app would for every stored value", () => {
    for (const stored of ["light", "dark", null, "purple", "throws"] as const) {
      const root = element();
      applyTheme(
        readTheme(() => storage(stored)),
        root,
      );
      expect(runScript(stored), `stored ${String(stored)}`).toEqual(root.attributes);
    }
    // Positive control: a stored choice really does mark the page.
    expect(runScript("dark").get("data-theme")).toBe("dark");
  });

  it("is loaded from the page's own origin in its head, before the app, as a classic script", () => {
    const head = page.slice(0, page.indexOf("</head>"));
    expect(head).toContain('<script src="/theme.js"></script>');
    expect(page.indexOf("/theme.js")).toBeLessThan(page.indexOf("/src/main.tsx"));
    expect(head).toContain('<meta name="color-scheme" content="light dark" />');
  });
});
