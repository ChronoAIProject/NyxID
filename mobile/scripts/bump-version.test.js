const assert = require("node:assert/strict");
const test = require("node:test");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

function fixture(t, profile, content) {
  const directory = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "nyxid-bump-version-")));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  fs.mkdirSync(path.join(directory, "scripts"));
  const script = path.join(directory, "scripts", "bump-version.js");
  fs.copyFileSync(path.join(__dirname, "bump-version.js"), script);
  const envFile = path.join(directory, `.env.${profile}`);
  if (content !== undefined) fs.writeFileSync(envFile, content);
  return {
    envFile,
    run: (...args) => spawnSync(process.execPath, [script, ...args], { cwd: directory, encoding: "utf8" }),
    read: () => fs.readFileSync(envFile, "utf8"),
  };
}

for (const profile of ["dev", "prod"]) {
  for (const target of ["ios", "android", "both"]) {
    test(`bumps only ${target} for ${profile} with unchanged CLI output`, (t) => {
      const prefix = profile.toUpperCase();
      const ios = `${prefix}_IOS_BUILD_NUMBER`;
      const android = `${prefix}_ANDROID_VERSION_CODE`;
      const f = fixture(t, profile, `# keep\n${ios} = 9\n${android}=12\nOTHER=unchanged\n`);
      const result = f.run(target, profile.toUpperCase());
      assert.equal(result.status, 0, result.stderr);
      assert.equal(result.stderr, "");
      assert.equal(f.read(), `# keep\n${ios} = ${target === "android" ? 9 : 10}\n${android}=${target === "ios" ? 12 : 13}\nOTHER=unchanged\n`);
      const lines = [];
      if (target !== "android") lines.push(`${ios}: 9 → 10`);
      if (target !== "ios") lines.push(`${android}: 12 → 13`);
      assert.equal(result.stdout, `${lines.join("\n")}\n\nWrote ${f.envFile}\n`);
    });
  }
}

test("defaults to prod, appends missing keys and handles empty and zero values", (t) => {
  const f = fixture(t, "prod", "OTHER=keep");
  assert.equal(f.run("both").status, 0);
  assert.equal(f.read(), "OTHER=keep\nPROD_IOS_BUILD_NUMBER=1\nPROD_ANDROID_VERSION_CODE=1\n");
  fs.writeFileSync(f.envFile, "PROD_IOS_BUILD_NUMBER=\nPROD_ANDROID_VERSION_CODE=0\n");
  const result = f.run("both");
  assert.equal(result.status, 0, result.stderr);
  assert.equal(f.read(), "PROD_IOS_BUILD_NUMBER=1\nPROD_ANDROID_VERSION_CODE=1");
  assert.equal(result.stdout, `PROD_IOS_BUILD_NUMBER: (unset) → 1\nPROD_ANDROID_VERSION_CODE: (unset) → 1\n\nWrote ${f.envFile}\n`);
});

test("rejects invalid arguments before writing, including regex metacharacters", (t) => {
  const original = "PROD_IOS_BUILD_NUMBER=7\n";
  const f = fixture(t, "prod", original);
  for (const args of [[], ["other"], ["ios.*"]]) {
    const result = f.run(...args);
    assert.equal(result.status, 1);
    assert.equal(result.stderr, "Usage: node scripts/bump-version.js <ios|android|both> [dev|prod]\n");
    assert.equal(result.stdout, "");
  }
  for (const profile of ["staging", "prod|dev", "dev.*", "__proto__"]) {
    const result = f.run("ios", profile);
    assert.equal(result.status, 1);
    assert.equal(result.stderr, "Profile must be 'dev' or 'prod'\n");
    assert.equal(result.stdout, "");
  }
  assert.equal(f.read(), original);
});

test("reports a missing env file without creating it", (t) => {
  const f = fixture(t, "dev");
  const result = f.run("both", "dev");
  assert.equal(result.status, 1);
  assert.equal(result.stderr, `${f.envFile} does not exist. Create it from .env.example first.\n`);
  assert.equal(result.stdout, "");
  assert.equal(fs.existsSync(f.envFile), false);
});
