// A reader for the app's own stylesheets, enough to check what they declare: rules and their declarations,
// and the colours their tokens resolve to under a theme. Used by the stylesheet tests only; the app never
// imports it.

export interface Declaration {
  selector: string;
  property: string;
  value: string;
}

export interface Rule {
  /** The rule's selector, whitespace collapsed; the innermost one, for a rule inside `@media`. */
  selector: string;
  declarations: Declaration[];
}

/** The rules of a stylesheet that declare anything, in order. */
export function rules(css: string): Rule[] {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const open: Rule[] = [];
  const found: Rule[] = [];
  let buffer = "";
  // Parentheses are counted so that a `;` inside `url(...)` does not end a declaration.
  let depth = 0;
  const flush = () => {
    const declaration = buffer.trim();
    buffer = "";
    const rule = open[open.length - 1];
    if (!declaration || !rule) return;
    const colon = declaration.indexOf(":");
    if (colon < 0) return;
    rule.declarations.push({
      selector: rule.selector,
      property: declaration.slice(0, colon).trim(),
      value: declaration
        .slice(colon + 1)
        .trim()
        .replace(/\s+/g, " "),
    });
  };
  for (const character of text) {
    if (character === "(") depth += 1;
    if (character === ")") depth -= 1;
    if (depth > 0) {
      buffer += character;
    } else if (character === "{") {
      const rule = { selector: buffer.trim().replace(/\s+/g, " "), declarations: [] };
      open.push(rule);
      found.push(rule);
      buffer = "";
    } else if (character === ";") {
      flush();
    } else if (character === "}") {
      flush();
      open.pop();
    } else {
      buffer += character;
    }
  }
  return found.filter((rule) => rule.declarations.length > 0);
}

/** Every declaration of a stylesheet, each with the selector of the rule it sits in. */
export function declarations(css: string): Declaration[] {
  return rules(css).flatMap((rule) => rule.declarations);
}

/** The custom properties declared by the rules whose selector is exactly `selector`, later ones winning. */
export function tokensOf(css: string, selector: string): Map<string, string> {
  const tokens = new Map<string, string>();
  for (const rule of rules(css)) {
    if (rule.selector !== selector) continue;
    for (const { property, value } of rule.declarations) if (property.startsWith("--")) tokens.set(property, value);
  }
  return tokens;
}

export type Rgb = [number, number, number];

/** An sRGB channel (0-255) made linear, as WCAG 2 defines it. */
function linear(channel: number): number {
  const value = channel / 255;
  return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
}

function gamma(value: number): number {
  const encoded = value <= 0.0031308 ? 12.92 * value : 1.055 * value ** (1 / 2.4) - 0.055;
  return Math.min(1, Math.max(0, encoded)) * 255;
}

/** WCAG 2's relative luminance. */
export function luminance([red, green, blue]: Rgb): number {
  return 0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue);
}

/** WCAG 2's contrast ratio of two colours, from 1 to 21. */
export function contrast(first: Rgb, second: Rgb): number {
  const [lighter, darker] = [luminance(first), luminance(second)].sort((a, b) => b - a) as [number, number];
  return (lighter + 0.05) / (darker + 0.05);
}

/** `#rrggbb` or `#rgb` as channels. */
export function hex(value: string): Rgb | null {
  const long = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(value);
  if (long) return [parseInt(long[1] ?? "", 16), parseInt(long[2] ?? "", 16), parseInt(long[3] ?? "", 16)];
  const short = /^#([0-9a-f])([0-9a-f])([0-9a-f])$/i.exec(value);
  if (short)
    return [parseInt((short[1] ?? "").repeat(2), 16), parseInt((short[2] ?? "").repeat(2), 16), parseInt((short[3] ?? "").repeat(2), 16)];
  return null;
}

/** Björn Ottosson's OKLab, the space `color-mix(in oklab, ...)` mixes in. */
function toOklab([red, green, blue]: Rgb): Rgb {
  const [r, g, b] = [linear(red), linear(green), linear(blue)];
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function fromOklab([lightness, a, b]: Rgb): Rgb {
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    gamma(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
    gamma(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
    gamma(-0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s),
  ];
}

/** `share` (0-1) of `first` and the rest of `second`, mixed in `space` as `color-mix()` mixes them. */
export function mix(space: string, first: Rgb, share: number, second: Rgb): Rgb {
  if (space === "oklab") {
    const [p, q] = [toOklab(first), toOklab(second)];
    return fromOklab([0, 1, 2].map((index) => (p[index] ?? 0) * share + (q[index] ?? 0) * (1 - share)) as Rgb);
  }
  return [0, 1, 2].map((index) => (first[index] ?? 0) * share + (second[index] ?? 0) * (1 - share)) as Rgb;
}

/** `text` split on the commas that are not inside parentheses. */
function topLevel(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let current = "";
  for (const character of text) {
    if (character === "(") depth += 1;
    if (character === ")") depth -= 1;
    if (character === "," && depth === 0) {
      parts.push(current.trim());
      current = "";
    } else {
      current += character;
    }
  }
  parts.push(current.trim());
  return parts;
}

const NAMED: Record<string, Rgb> = { white: [255, 255, 255], black: [0, 0, 0] };

/**
 * The opaque colour `value` comes to with `tokens` declared, or `null` for anything that is not one: a
 * gradient, a translucent colour, a token nobody declared and no fallback. `var()` takes its fallback when
 * the token is undeclared, as CSS does.
 */
export function resolve(value: string, tokens: Map<string, string>, seen: Set<string> = new Set()): Rgb | null {
  const text = value.trim();
  const literal = hex(text) ?? NAMED[text] ?? null;
  if (literal) return literal;
  const reference = /^var\(\s*(--[\w-]+)\s*(?:,(.*))?\)$/s.exec(text);
  if (reference) {
    const name = reference[1] ?? "";
    const declared = tokens.get(name);
    if (declared !== undefined && !seen.has(name)) return resolve(declared, tokens, new Set([...seen, name]));
    return reference[2] === undefined ? null : resolve(reference[2], tokens, seen);
  }
  const mixed = /^color-mix\(\s*in\s+(\w+)\s*,(.*)\)$/s.exec(text);
  if (mixed) {
    const [first, second] = topLevel(mixed[2] ?? "");
    if (first === undefined || second === undefined) return null;
    const share = (part: string) => /\s(\d+(?:\.\d+)?)%$/.exec(part);
    const firstShare = share(first);
    const secondShare = share(second);
    const firstColour = resolve(firstShare ? first.slice(0, firstShare.index) : first, tokens, seen);
    const secondColour = resolve(secondShare ? second.slice(0, secondShare.index) : second, tokens, seen);
    if (!firstColour || !secondColour) return null;
    const weight = firstShare ? Number(firstShare[1]) / 100 : secondShare ? 1 - Number(secondShare[1]) / 100 : 0.5;
    return mix(mixed[1] ?? "", firstColour, weight, secondColour);
  }
  return null;
}

/** Channels as `#rrggbb`, for a readable failure. */
export function toHex(colour: Rgb): string {
  return `#${colour.map((channel) => Math.round(channel).toString(16).padStart(2, "0")).join("")}`;
}
