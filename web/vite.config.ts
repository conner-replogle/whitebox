import path from "node:path";
import { cloudflare } from "@cloudflare/vite-plugin";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import pkg from "./package.json" with { type: "json" };

// The Cloudflare plugin runs worker/ in workerd during `vite dev` (same
// runtime as production, Durable Object included) and builds client + worker
// into one deployable Worker on `vite build`.
export default defineConfig({
  plugins: [react(), tailwindcss(), cloudflare()],
  define: { __APP_VERSION__: JSON.stringify(pkg.version) },
  resolve: {
    alias: {
      "@": path.resolve(import.meta.dirname, "src"),
      "@shared": path.resolve(import.meta.dirname, "shared"),
      "@proto": path.resolve(import.meta.dirname, "../proto/ts"),
    },
  },
});
