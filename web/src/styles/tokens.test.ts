import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { avatarTint } from "../format";

const app = readFileSync(new URL("./app.css", import.meta.url), "utf8");
const editor = readFileSync(new URL("./editor.css", import.meta.url), "utf8");

/**
 * Every colour and every corner in the stylesheets comes from a token, so that a theme (a dark one, a
 * deployment's own corners) is a matter of declaring tokens again rather than hunting literals through
 * two thousand lines. A token is a custom property declared in a block whose selector starts `:root`
 * (`:root`, `:root, .brand-scope`, and later `:root[data-theme=...]`); nothing else may write a colour.
 */

interface Declaration {
  selector: string;
  property: string;
  value: string;
}

/** The declarations of a stylesheet, each with the selector of the rule it sits in. */
function declarations(css: string): Declaration[] {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const selectors: string[] = [];
  const found: Declaration[] = [];
  let buffer = "";
  const flush = () => {
    const declaration = buffer.trim();
    buffer = "";
    if (!declaration) return;
    const colon = declaration.indexOf(":");
    if (colon < 0) return;
    found.push({
      selector: selectors[selectors.length - 1] ?? "",
      property: declaration.slice(0, colon).trim(),
      value: declaration.slice(colon + 1).trim(),
    });
  };
  for (const character of text) {
    if (character === "{") {
      selectors.push(buffer.trim());
      buffer = "";
    } else if (character === ";") {
      flush();
    } else if (character === "}") {
      flush();
      selectors.pop();
    } else {
      buffer += character;
    }
  }
  return found;
}

const COLOUR_LITERAL = /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(/;

function declaresATheToken(declaration: Declaration): boolean {
  return declaration.property.startsWith("--") && declaration.selector.startsWith(":root");
}

/** Each declaration that writes a colour out rather than naming a token, as `file: selector { property: value }`. */
function colourLiterals(file: string, css: string): string[] {
  return declarations(css)
    .filter((declaration) => !declaresATheToken(declaration) && COLOUR_LITERAL.test(declaration.value))
    .map(({ selector, property, value }) => `${file}: ${selector} { ${property}: ${value} }`);
}

/** Each corner written out rather than taken from a radius token. */
function literalRadii(file: string, css: string): string[] {
  return declarations(css)
    .filter((declaration) => /^border(-[a-z]+)*-radius$/.test(declaration.property) && !declaration.value.startsWith("var(--radius-"))
    .map(({ selector, property, value }) => `${file}: ${selector} { ${property}: ${value} }`);
}

describe("the stylesheets take every colour and corner from a token", () => {
  it("writes no colour literal outside the blocks that declare the tokens", () => {
    const literals = [...colourLiterals("app.css", app), ...colourLiterals("editor.css", editor)];
    expect(literals).toEqual([]);
  });

  it("gives every border-radius a radius token", () => {
    const radii = [...literalRadii("app.css", app), ...literalRadii("editor.css", editor)];
    expect(radii).toEqual([]);
  });

  it("gives no component an inline corner of its own", () => {
    const sources = import.meta.glob<string>("../**/*.tsx", { query: "?raw", import: "default", eager: true });
    expect(Object.keys(sources).length).toBeGreaterThan(20);
    const inline = Object.entries(sources)
      .flatMap(([path, source]) => [...source.matchAll(/borderRadius:\s*([^,}\n]+)/g)].map((match) => `${path}: ${match[1] ?? ""}`))
      .filter((found) => !found.includes(': "var(--radius-'));
    expect(inline).toEqual([]);
  });

  it("finds the declarations it checks, so an empty answer above is not a parser that read nothing", () => {
    const all = [...declarations(app), ...declarations(editor)];
    // Positive controls: the token block is read as tokens, and an ordinary rule is read as a rule.
    expect(all.some((d) => d.selector === ":root" && d.property === "--accent")).toBe(true);
    expect(all.filter((d) => /radius$/.test(d.property)).length).toBeGreaterThan(50);
    expect(all.filter((d) => d.selector === ".btn.primary").length).toBeGreaterThan(0);
    // And a literal in an ordinary rule is caught, while the same literal declaring a token is not.
    expect(colourLiterals("x", ".a { color: #ffffff; }")).toEqual(["x: .a { color: #ffffff }"]);
    expect(colourLiterals("x", ":root { --a: #ffffff; }")).toEqual([]);
    expect(colourLiterals("x", ".a { --a: rgba(0, 0, 0, 0.5); }")).toHaveLength(1);
    expect(literalRadii("x", ".a { border-radius: 8px; }")).toHaveLength(1);
    expect(literalRadii("x", ".a { border-radius: var(--radius-sm); }")).toEqual([]);
  });
});

describe("every token the app names is one the stylesheet declares", () => {
  const declared = new Set(
    [...declarations(app), ...declarations(editor)].filter(declaresATheToken).map((declaration) => declaration.property),
  );
  const named = (text: string) => [...text.matchAll(/var\((--[\w-]+)/g)].map((match) => match[1] ?? "");

  it("names no undeclared token in either stylesheet", () => {
    expect(declared.has("--accent")).toBe(true);
    const used = [...named(app), ...named(editor)];
    expect(used.length).toBeGreaterThan(100);
    expect(used.filter((name) => !declared.has(name))).toEqual([]);
  });

  it("tints an avatar with a declared pair, the same pair for the same person", () => {
    const keys = Array.from({ length: 60 }, (_, index) => `person${index}@example.com`);
    const tints = keys.map(avatarTint);
    const names = tints.flatMap((tint) => [...named(tint.background), ...named(tint.color)]);
    expect(names.filter((name) => !declared.has(name))).toEqual([]);
    // Sixty people spread across all six pairs, and a person keeps theirs.
    expect(new Set(tints.map((tint) => tint.background)).size).toBe(6);
    expect(avatarTint("201")).toEqual(avatarTint("201"));
  });
});
