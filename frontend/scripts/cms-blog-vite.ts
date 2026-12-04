import path from "node:path";
import type { Plugin } from "vite";
import { loadBlogBundle } from "./cms-blog-sync.mjs";

export function cmsBlogSnapshot(root: string): string {
  return path.resolve(root, process.env.CMS_BLOG_SNAPSHOT_FILE || "content/cms-blog.json");
}

export function cmsBlogMedia(root: string): Plugin {
  const bundle = () => loadBlogBundle(cmsBlogSnapshot(root));
  return {
    name: "approved-cms-blog-media",
    async buildStart() { await bundle(); },
    async generateBundle() {
      for (const asset of (await bundle()).media) this.emitFile({ type: "asset", fileName: `cms-media/${asset.filename}`, source: asset.bytes });
    },
    async configureServer(server) {
      const assets = new Map((await bundle()).media.map((asset) => [`/cms-media/${asset.filename}`, asset]));
      server.middlewares.use((req, res, next) => {
        const pathname = new URL(req.url || "/", "http://localhost").pathname;
        if (!pathname.startsWith("/cms-media/")) return next();
        const asset = assets.get(pathname);
        res.setHeader("X-Content-Type-Options", "nosniff");
        if (!asset) { res.statusCode = 404; res.end(); return; }
        if (req.method !== "GET" && req.method !== "HEAD") { res.statusCode = 405; res.end(); return; }
        res.setHeader("Content-Type", asset.mime);
        res.setHeader("Cache-Control", "no-cache");
        res.end(req.method === "HEAD" ? undefined : asset.bytes);
      });
    },
  };
}
