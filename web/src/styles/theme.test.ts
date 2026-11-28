import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { contrast, hex, luminance, mix, resolve, rules, tokensOf, toHex, type Rgb } from "./css";

const app = readFileSync(new URL("./app.css", import.meta.url), "utf8");
const editor = readFileSync(new URL("./editor.css", import.meta.url), "utf8");

const BASE = ":root";
const LIGHT = ':root, [data-theme="light"]';
const DARK = ':root[data-theme="dark"], [data-theme="dark"]';
const SYSTEM_DARK = ':root:not([data-theme="light"])';
const DERIVED = ":root, [data-theme]";

/** Every token a theme resolves against: what no theme changes, the theme's own, and what is derived. */
function theme(selector: string, brand: Record<string, string> = {}): Map<string, string> {
  return new Map([...tokensOf(app, BASE), ...Object.entries(brand), ...tokensOf(app, selector), ...tokensOf(app, DERIVED)]);
}

const THEMES = { light: theme(LIGHT), dark: theme(DARK) };

function colour(tokens: Map<string, string>, token: string): Rgb {
  const resolved = resolve(`var(${token})`, tokens);
  if (!resolved) throw new Error(`${token} does not resolve to an opaque colour`);
  return resolved;
}

/** WCAG 2 AA: 4.5:1 for text, 3:1 for a graphic such as an icon (1.4.11). */
const TEXT = 4.5;
const GRAPHIC = 3;

/** The pairs body text is set in, each a text token on the ground it sits on. */
const TEXT_PAIRS: [string, string][] = [
  ...["--text", "--text-2"].flatMap((text) => ["--bg", "--surface", "--surface-2"].map((ground): [string, string] => [text, ground])),
  // Accent text is set in --accent-ink: the stock orange is a fill (3.67:1 on white), the ink shade of it is text.
  ["--accent-ink", "--surface"],
  ["--accent-ink", "--bg"],
  ["--on-accent", "--accent"],
  ["--on-accent", "--accent-fill-hover"],
  ["--accent-hover", "--accent-soft"],
  ["--accent-ink", "--accent-soft"],
  ["--ok-strong", "--ok-soft"],
  ["--ok-ink", "--ok-soft"],
  ["--warn", "--warn-soft"],
  ["--warn-ink", "--warn-soft"],
  ["--crit-strong", "--crit-soft"],
  ["--crit-ink", "--crit-soft"],
  ["--crit", "--surface"],
  ["--warn", "--surface"],
  ["--idle", "--idle-soft"],
  ["--toast-text", "--toast-bg"],
  ["--toast-text", "--toast-error-bg"],
  ...["start", "route", "prompt", "people", "message", "voice_ai", "end"].flatMap((family): [string, string][] => [
    [`--fam-${family}-fg`, "--surface"],
    [`--fam-${family}-fg`, "--surface-2"],
  ]),
  ...[1, 2, 3, 4, 5, 6].map((n): [string, string] => [`--avatar-${n}-fg`, `--avatar-${n}-bg`]),
  // The selected sidebar item: the brand's two ends at 16% over the sidebar, which is what --tube-soft paints.
  ["--text", "color-mix(in srgb, var(--tube-start) 16%, var(--surface))"],
  ["--text", "color-mix(in srgb, var(--tube-end) 16%, var(--surface))"],
];

/** Grounds that are gradients, which a rule's pair cannot resolve; each is checked in TEXT_PAIRS instead. */
const GRADIENT_GROUNDS = new Set(["var(--tube-soft)"]);

/** A block family's tile holds only its icon, so it is a graphic. */
const GRAPHIC_PAIRS: [string, string][] = [
  // The accent as a fill or a stroke (the brand, the call's path, a focus ring) against the grounds it is drawn on.
  ["--accent", "--surface"],
  ["--accent", "--bg"],
  ["--tube-end", "--surface"],
  ["--tube-end", "--bg"],
  ...["start", "route", "prompt", "people", "message", "voice_ai", "end"].map((family): [string, string] => [
    `--fam-${family}-fg`,
    `--fam-${family}-bg`,
  ]),
];

/** Each rule in either stylesheet that sets its own text colour on its own ground, both from tokens. */
function rulePairs(): { selector: string; text: string; ground: string }[] {
  return [...rules(app), ...rules(editor)].flatMap((rule) => {
    const text = rule.declarations.find((d) => d.property === "color")?.value;
    const ground = rule.declarations.find((d) => d.property === "background" || d.property === "background-color")?.value;
    if (!text || !ground || !text.startsWith("var(") || !ground.startsWith("var(")) return [];
    return [{ selector: rule.selector, text, ground }];
  });
}

describe("the luminance and contrast the theme checks use", () => {
  it("are WCAG 2's, checked against its published values", () => {
    // WCAG's extremes, #767676 (the grey every accessibility guide quotes at 4.54:1 on white) and the
    // channel weights, which are the luminance of pure red, green and blue.
    const white: Rgb = [255, 255, 255];
    expect(contrast([0, 0, 0], white)).toBeCloseTo(21, 5);
    expect(contrast(white, white)).toBe(1);
    expect(contrast(hex("#767676") ?? white, white).toFixed(2)).toBe("4.54");
    expect(contrast(hex("#777777") ?? white, white).toFixed(2)).toBe("4.48");
    expect(luminance([255, 0, 0])).toBeCloseTo(0.2126, 9);
    expect(luminance([0, 255, 0])).toBeCloseTo(0.7152, 9);
    expect(luminance([0, 0, 255])).toBeCloseTo(0.0722, 9);
  });

  it("mixes in OKLab as color-mix does: the ends are the colours themselves and white stays white", () => {
    const indigo = hex("#4f46e5") ?? [0, 0, 0];
    expect(toHex(mix("oklab", indigo, 1, [255, 255, 255]))).toBe("#4f46e5");
    expect(toHex(mix("oklab", indigo, 0, [255, 255, 255]))).toBe("#ffffff");
    // Mid-grey in OKLab is lighter than the sRGB average, as the space is perceptual: L 0.5 is #636363.
    expect(toHex(mix("oklab", [0, 0, 0], 0.5, [255, 255, 255]))).toBe("#636363");
    expect(toHex(mix("srgb", [0, 0, 0], 0.5, [255, 255, 255]))).toBe("#808080");
  });
});

describe("the dark theme", () => {
  const dark = tokensOf(app, DARK);
  const system = tokensOf(app, SYSTEM_DARK);
  const light = tokensOf(app, LIGHT);

  it("is declared identically for a reader who chose it and one whose system prefers it", () => {
    expect(dark.size).toBeGreaterThan(80);
    expect([...system]).toEqual([...dark]);
    // Positive control: the comparison sees a difference when there is one.
    const altered = new Map(system);
    altered.set("--text", "#ffffff");
    expect([...altered]).not.toEqual([...dark]);
  });

  it("gives every colour token of the light theme a value of its own, and nothing the light theme lacks", () => {
    expect([...dark.keys()].sort()).toEqual([...light.keys()].sort());
  });

  it("leaves the QR code dark on light", () => {
    const base = tokensOf(app, BASE);
    expect(base.get("--qr-dark")).toBe("#101828");
    expect(base.get("--qr-light")).toBe("#ffffff");
    expect(dark.has("--qr-dark") || dark.has("--qr-light")).toBe(false);
  });

  it("derives nothing from white or black: lighter shades mix with the surface, deeper ones with the theme's ink", () => {
    const derived = [...tokensOf(app, DERIVED).values()];
    expect(derived.length).toBeGreaterThan(8);
    expect(derived.filter((value) => /\b(white|black)\b/.test(value))).toEqual([]);
  });
});

describe("every text and ground pair reads in both themes", () => {
  for (const [name, tokens] of Object.entries(THEMES)) {
    it(`meets WCAG AA in the ${name} theme`, () => {
      const failures = [
        ...TEXT_PAIRS.map(([text, ground]) => ({ where: "", text, ground, needs: TEXT })),
        ...GRAPHIC_PAIRS.map(([text, ground]) => ({ where: "", text, ground, needs: GRAPHIC })),
        ...rulePairs()
          .filter((pair) => !/^\.t-/.test(pair.selector) && !GRADIENT_GROUNDS.has(pair.ground))
          .map((pair) => ({ where: `${pair.selector}: `, text: pair.text, ground: pair.ground, needs: TEXT })),
      ].flatMap(({ where, text, ground, needs }) => {
        const asToken = (value: string) => (value.startsWith("--") ? `var(${value})` : value);
        const foreground = resolve(asToken(text), tokens);
        const background = resolve(asToken(ground), tokens);
        if (!foreground || !background) return [`${where}${text} on ${ground}: does not resolve`];
        const ratio = contrast(foreground, background);
        return ratio >= needs
          ? []
          : [`${where}${text} ${toHex(foreground)} on ${ground} ${toHex(background)}: ${ratio.toFixed(2)}:1 < ${needs}:1`];
      });
      expect(failures).toEqual([]);
    });
  }

  it("checks the rules that set their own text colour on their own ground, not an empty list", () => {
    const pairs = rulePairs().map((pair) => pair.selector);
    expect(pairs).toContain(".pill.ok");
    expect(pairs).toContain(".notice.info");
    expect(pairs.length).toBeGreaterThan(10);
  });

  it("puts ink on the stock orange and white on every accent the server takes, in the light theme", () => {
    // The orange is a fill: white on it reaches only 3.67:1, ink 4.95:1.
    expect(toHex(colour(theme(LIGHT), "--on-accent"))).toBe("#161616");
    expect(contrast(colour(theme(LIGHT), "--on-accent"), colour(theme(LIGHT), "--accent"))).toBeGreaterThanOrEqual(TEXT);
    // The darkest and the lightest accents the server takes (white must read on them), and the old indigo.
    for (const accent of ["#000000", "#0f766e", "#4f46e5", "#767676"]) {
      expect(toHex(colour(theme(LIGHT, { "--brand-accent": accent }), "--on-accent")), accent).toBe("#ffffff");
    }
  });

  it("derives a readable dark accent from any accent the server takes", () => {
    // The server takes an accent only when white text reaches 4.5:1 on it, so the darkest it can be is
    // black. A spread of the extremes: black, the primaries at full strength and dark, and the stock one.
    const accents = ["#000000", "#0000ff", "#b00000", "#006400", "#4f46e5", "#1e3a8a", "#3b0764", "#767676", "#0f766e"];
    const failures = accents.flatMap((accent) => {
      const tokens = theme(DARK, { "--brand-accent": accent });
      const derived = colour(tokens, "--accent");
      return ["--on-accent", "--surface", "--surface-2", "--bg"]
        .map((ground) => ({ ground, ratio: contrast(derived, colour(tokens, ground)) }))
        .filter(({ ratio }) => ratio < TEXT)
        .map(({ ground, ratio }) => `${accent} -> ${toHex(derived)} on ${ground}: ${ratio.toFixed(2)}`);
    });
    expect(failures).toEqual([]);
    // A dark accent the deployment gave is taken as it is.
    expect(toHex(colour(theme(DARK, { "--brand-accent-dark": "#8899ff" }), "--accent"))).toBe("#8899ff");
    // And the light theme takes the light accent unchanged.
    expect(toHex(colour(theme(LIGHT, { "--brand-accent": "#0f766e" }), "--accent"))).toBe("#0f766e");
  });
});
