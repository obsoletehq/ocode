import { resolve } from "node:path";
import react from "@vitejs/plugin-react";
import type { Plugin } from "vite";
import { defineConfig } from "vitest/config";

/** Preloads the Latin fonts; other subsets load when a glyph needs them. */
function fontPreloads(): Plugin {
  return {
    name: "ocode-font-preloads",
    apply: "build",
    transformIndexHtml: {
      order: "post",
      handler(_html, context) {
        return Object.keys(context.bundle ?? {}).flatMap((file) => {
          if (!/(?:golos-text|jetbrains-mono)-latin-wght-normal-[^/]*\.woff2$/.test(file)) return [];
          const attrs = { rel: "preload", as: "font", type: "font/woff2", href: `/${file}`, crossorigin: "" };
          return [{ tag: "link", attrs, injectTo: "head" as const }];
        });
      },
    },
  };
}

export default defineConfig({
  plugins: [react(), fontPreloads()],
  build: {
    // Embedded into the binary by crates/ocode-server; see web/README.md.
    outDir: resolve(import.meta.dirname, "../crates/ocode-server/assets"),
    emptyOutDir: true,
    assetsInlineLimit: 0,
    modulePreload: { polyfill: false },
    rolldownOptions: {
      output: {
        // The server caches names with a hex hash forever.
        hashCharacters: "hex",
        entryFileNames: "assets/[name]-[hash:12].js",
        chunkFileNames: "assets/[name]-[hash:12].js",
        assetFileNames: "assets/[name]-[hash:12][extname]",
      },
    },
  },
  server: {
    host: "127.0.0.1",
    port: 5173,
    // Against a real server: OCODE_PORT=1234 npm run dev. The server checks Host and Origin.
    proxy: process.env.OCODE_PORT
      ? {
          "/api": {
            target: `http://127.0.0.1:${process.env.OCODE_PORT}`,
            changeOrigin: true,
            ws: true,
            headers: { origin: `http://127.0.0.1:${process.env.OCODE_PORT}` },
          },
        }
      : undefined,
  },
  test: {
    environment: "jsdom",
    include: ["src/**/*.test.{ts,tsx}"],
    setupFiles: ["src/test-setup.ts"],
    css: false,
    maxWorkers: 2,
  },
});
