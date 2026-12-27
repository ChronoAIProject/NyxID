const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const mobile = process.cwd();
const modules = path.resolve(__dirname, "../node_modules");

function unusedDependencies(directory) {
  const manifest = JSON.parse(fs.readFileSync(path.join(directory, "package.json"), "utf8"));
  const output = execFileSync(
    path.join(modules, ".bin/knip"),
    [
      "--config", path.resolve(__dirname, "../knip.json"),
      "--production", "--include", "dependencies", "--reporter", "json",
      "--no-exit-code", "--no-progress", "--no-config-hints",
    ],
    { cwd: directory, encoding: "utf8" },
  );
  const report = JSON.parse(output);
  const root = report.issues.find((entry) => entry.file === "package.json");
  const names = (root?.dependencies ?? []).map((issue) => issue.name);
  return new Set(names.filter((name) => Object.hasOwn(manifest.dependencies ?? {}, name)));
}

function baseline(revision) {
  const snapshot = fs.mkdtempSync(path.join(os.tmpdir(), "nyxid-knip-"));
  try {
    const archive = path.join(snapshot, "base.tar");
    execFileSync("git", ["archive", "--output", archive, revision, "mobile", "shared"], {
      cwd: path.dirname(mobile),
    });
    execFileSync("tar", ["-xf", archive, "-C", snapshot]);
    const directory = path.join(snapshot, "mobile");
    fs.symlinkSync(modules, path.join(directory, "node_modules"), "dir");
    return unusedDependencies(directory);
  } finally {
    fs.rmSync(snapshot, { recursive: true, force: true });
  }
}

const revision = execFileSync(
  "git",
  ["rev-parse", "--verify", "--end-of-options", process.argv[2] ?? "origin/dev"],
  { encoding: "utf8" },
).trim();
const previous = baseline(revision);
const added = [...unusedDependencies(mobile)].filter((name) => !previous.has(name)).sort();
const lines = ["### Mobile dependency review (Knip)", ""];
if (added.length) {
  lines.push("Check native use, Expo plugins, autolinking and dynamic imports before removing any package.", "");
  for (const name of added) {
    lines.push(`- \`${name}\` in \`mobile/package.json\``);
    if (process.env.GITHUB_ACTIONS) {
      console.log(`::warning file=mobile/package.json::Knip found a newly unused runtime dependency: ${name}`);
    }
  }
} else {
  lines.push("No newly unused runtime dependencies.");
}
lines.push("", `Reproduce from the repository root with \`pnpm --dir mobile check:unused ${revision}\`.`, "");
const summary = lines.join("\n");
console.log(summary);
if (process.env.GITHUB_STEP_SUMMARY) {
  fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, summary);
}
