// The UI is built into web/dist, which the siphon-pbx binary embeds. `npm run dev` serves it on
// its own port and hands /api to a siphon-pbx running on the default address. The proxy passes on
// the Host the browser sent, which is how siphon-pbx tells its sites apart: with
// SIPHON_PBX_PUBLIC_URL=http://localhost:5173, localhost is the operator console, and an
// organisation given the hostname office.localhost opens at http://office.localhost:5173.
import { defineConfig } from "vitest/config";

// A path next to this file, from the URL the module was loaded at (no Node typings are installed).
const here = (name: string) => decodeURIComponent(new URL(name, import.meta.url).pathname);

export default defineConfig({
  // Relative URLs, so a page served under a proxy's path prefix loads its files through the <base> the server writes.
  base: "./",
  oxc: { jsx: { runtime: "automatic" } },
  resolve: {
    // JsSIP (the browser phone) depends on `debug` and `events`. Both are a few lines of use, `debug` was
    // hijacked in the September 2025 npm compromise, and neither is worth a place in what the binary
    // embeds, so they are replaced by files of our own and `sdp-transform` is the one package JsSIP
    // leaves in the bundle. Applies to every build and to the tests; see docs/supply-chain.md.
    alias: {
      debug: here("./shims/debug.cjs"),
      events: here("./shims/events.cjs"),
    },
  },
  server: {
    proxy: { "/api": "http://127.0.0.1:8080" },
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
  },
  test: {
    environment: "node",
    include: ["src/**/*.test.ts"],
  },
});
