// The UI is built into web/dist, which the siphon-pbx binary embeds. `npm run dev` serves it on
// its own port and hands /api to a siphon-pbx running on the default address. The proxy passes on
// the Host the browser sent, which is how siphon-pbx tells its sites apart: with
// SIPHON_PBX_PUBLIC_URL=http://localhost:5173, localhost is the operator console, and an
// organisation given the hostname office.localhost opens at http://office.localhost:5173.
import { defineConfig } from "vitest/config";

export default defineConfig({
  oxc: { jsx: { runtime: "automatic" } },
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
