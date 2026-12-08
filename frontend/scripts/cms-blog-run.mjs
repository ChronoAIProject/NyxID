import { randomUUID } from "node:crypto";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { assertCurrentExport, configFromEnvironment, loadEnvironment, safeFailure, syncBlog } from "./cms-blog-sync.mjs";
import { runCommand } from "./cms-blog-process.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
try {
  await loadEnvironment();
  const mode = process.argv[2];
  if (!["dev", "build"].includes(mode)) throw new Error("Expected dev or build");
  const config = configFromEnvironment();
  const result = await syncBlog(config);
  console.info(`CMS website snapshot ${result.revision}: ${result.articleCount} articles, ${result.mediaCount} images`);
  const env = { ...process.env, CMS_BLOG_SNAPSHOT_FILE: result.snapshotFile, VITE_WEBSITE_BLOG_MENU_ENABLED: "true" };
  const executable = mode === "dev" ? process.execPath : (process.platform === "win32" ? "npm.cmd" : "npm");
  const args = mode === "dev" ? [path.join(root, "node_modules/vite/bin/vite.js"), ...process.argv.slice(3)] : ["run", "build"];
  await runCommand(executable, args, { cwd: root, env });
  if (mode === "build") await assertCurrentExport(config, result.revision);
} catch (error) {
  console.error(`CMS website failed [trace=${randomUUID()}]: ${safeFailure(error)}`); process.exitCode = 1;
}
