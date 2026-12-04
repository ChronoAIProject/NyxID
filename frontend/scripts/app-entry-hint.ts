import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import type { Plugin } from "vite";

/** A classic head script must run before the prerendered public body is parsed. */
export function appEntryHint(root: string): Plugin {
  const source = fs.readFileSync(path.join(root, "scripts/app-entry-hint.js"), "utf8");
  const fileName = `assets/app-entry-hint-${createHash("sha256").update(source).digest("hex").slice(0, 16)}.js`;
  return {
    name: "app-entry-hint",
    configureServer(server) {
      server.middlewares.use("/app-entry-hint.js", (_request, response) => {
        response.setHeader("Content-Type", "text/javascript");
        response.setHeader("Cache-Control", "no-store");
        response.end(source);
      });
    },
    transformIndexHtml: {
      order: "post",
      handler: (_html, context) => [{
        tag: "script",
        attrs: { src: context.server ? "/app-entry-hint.js" : `/${fileName}` },
        injectTo: "head-prepend",
      }],
    },
    generateBundle() {
      this.emitFile({ type: "asset", fileName, source });
    },
  };
}
