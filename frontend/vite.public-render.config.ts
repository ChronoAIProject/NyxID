import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import path from "node:path";
import { getPublicOrigin } from "./scripts/public-origin.mjs";
import { cmsBlogSnapshot } from "./scripts/cms-blog-vite";
export default defineConfig({
  define: { __NYXID_PUBLIC_ORIGIN__: JSON.stringify(getPublicOrigin()) },
  plugins: [react()],
  resolve: { alias: { "@": path.resolve(import.meta.dirname, "src"), "@cms-blog-snapshot": cmsBlogSnapshot(import.meta.dirname) } },
  build: {
    ssr: "scripts/public-render.tsx",
    outDir: ".public-render",
    sourcemap: false,
    rollupOptions: { output: { entryFileNames: "public-render.js" } },
  },
});
