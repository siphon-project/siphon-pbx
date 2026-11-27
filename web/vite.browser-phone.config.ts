// The browser phone the headless end-to-end test drives (deploy/e2e/browser.sh): one page and its script,
// built from the same pinned JsSIP with the same `debug` and `events` replacements as the console, into
// web/dist-browser-phone. It is a test fixture, so it is never part of web/dist and the binary does not
// embed it.
import { defineConfig, mergeConfig } from "vite";
import base from "./vite.config.ts";

export default mergeConfig(
  base,
  defineConfig({
    // Relative asset URLs: the collector serves the page from wherever it was copied to.
    base: "./",
    // The console's fonts and theme script are not this page's.
    publicDir: false,
    build: {
      outDir: "dist-browser-phone",
      emptyOutDir: true,
      rollupOptions: {
        input: decodeURIComponent(new URL("./browser-phone.html", import.meta.url).pathname),
      },
    },
  }),
);
