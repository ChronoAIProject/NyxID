import { createHash } from "node:crypto";
import path from "node:path";
import { build, type Plugin } from "vite";

/** A classic head script must run before the prerendered public body is parsed. */
export async function appEntryHint(root: string): Promise<Plugin> {
  const result = await build({
    root,
    configFile: false,
    logLevel: "warn",
    build: {
      write: false,
      lib: { entry: path.join(root, "scripts/browser-entry.js"), formats: ["iife"], name: "appEntryHint" },
    },
  });
  const bundle = Array.isArray(result) ? result[0] : result;
  if (!("output" in bundle)) throw new Error("Expected a standalone app entry hint");
  const source = bundle.output[0].code;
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
