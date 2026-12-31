import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import path from "node:path";

/**
 * The join page (src/join): a small static page people open from a listening
 * session's invite link, published with the help site under /join/.
 *   npx vite build --config vite.join.config.ts --outDir <site>/join
 */
export default defineConfig({
  plugins: [react()],
  root: path.resolve(import.meta.dirname, "src/join"),
  base: "./",
  build: { outDir: path.resolve(import.meta.dirname, "site/join"), emptyOutDir: true, sourcemap: false },
});
