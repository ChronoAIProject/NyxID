const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");

test("removing a final import warns only about the newly unused runtime dependency", (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "knip-test-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const mobile = path.join(root, "mobile");
  fs.mkdirSync(mobile);
  fs.mkdirSync(path.join(root, "shared"));
  fs.writeFileSync(path.join(root, "shared", "index.ts"), "export {};");
  const manifest = path.join(mobile, "package.json");
  const source = path.join(mobile, "index.ts");
  const original = JSON.stringify({
    name: "mobile-fixture",
    dependencies: { "@tanstack/react-query": "*", "expo-dev-client": "*", zod: "*" },
    devDependencies: { jest: "*" },
  });
  fs.writeFileSync(manifest, original);
  fs.writeFileSync(source, 'import "@tanstack/react-query"; import "expo-dev-client";');
  const git = (...args) => execFileSync("git", args, { cwd: root, encoding: "utf8" }).trim();
  git("init", "--quiet");
  git("add", "mobile", "shared");
  const base = git("write-tree");

  fs.writeFileSync(source, "export {};");
  fs.symlinkSync(path.resolve(__dirname, "../node_modules"), path.join(mobile, "node_modules"), "dir");
  const summaryPath = path.join(root, "summary.md");
  const output = execFileSync(process.execPath, [path.join(__dirname, "unused-dependencies.js"), base], {
    cwd: mobile,
    encoding: "utf8",
    env: { ...process.env, GITHUB_STEP_SUMMARY: summaryPath, GITHUB_ACTIONS: "true" },
  });
  const summary = fs.readFileSync(summaryPath, "utf8");
  assert.match(output, /::warning file=mobile\/package.json::.*@tanstack\/react-query/);
  assert.ok(summary.includes("`@tanstack/react-query` in `mobile/package.json`"));
  assert.ok(summary.includes(`pnpm --dir mobile check:unused ${base}`));
  assert.doesNotMatch(summary, /expo-dev-client|zod|jest/);
  assert.equal(fs.readFileSync(manifest, "utf8"), original);
});
