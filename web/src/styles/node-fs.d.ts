// The one piece of Node the stylesheet guard (tokens.test.ts) uses, declared here rather than by adding
// @types/node for it. Vitest hands a test an empty string for a stylesheet, even asked for `?raw`, so
// the guard reads the files from disk instead.
declare module "node:fs" {
  export function readFileSync(path: URL, encoding: "utf8"): string;
}
