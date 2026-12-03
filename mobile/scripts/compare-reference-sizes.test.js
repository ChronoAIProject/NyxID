const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const os = require("node:os");
const path = require("node:path");
const { compareReferenceSizes } = require("./compare-reference-sizes");

test("pairs only matching base/head reference archives and rejects incomplete or malformed inputs", async (t) => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "reference-packages-"));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const base = "a".repeat(40);
  const head = "b".repeat(40);
  for (const [revision, sizes] of [
    ["base", [400, 55, 31_500_000]],
    ["head", [400, 49, 31_500_010]],
  ]) {
    for (const [i, profile] of [
      "android-aab",
      "android-arm64-apk",
      "ios-reference-ipa",
    ].entries()) {
      const folder = path.join(
        dir,
        `reference-${revision}-${profile.split("-")[0]}`,
      );
      await fs.mkdir(folder, { recursive: true });
      await fs.writeFile(path.join(folder, profile), "   " + sizes[i] + "\n");
    }
  }
  const markdown = await compareReferenceSizes(dir, base, head);
  assert.ok(markdown.includes(base) && markdown.includes(head));
  assert.match(markdown, /AAB \| 400 \| 400 \| 0/);
  assert.match(markdown, /APK \| 55 \| 49 \| -6/);
  assert.match(
    markdown,
    /31500000 \| 31500010 \| \+10 .*30 MiB \| Over budget/,
  );
  await assert.rejects(compareReferenceSizes(dir, "main", head), /SHAs/);
  const file = path.join(dir, "reference-head-ios", "ios-reference-ipa");
  await fs.writeFile(file, "0");
  await assert.rejects(
    compareReferenceSizes(dir, base, head),
    /invalid package/i,
  );
  await fs.writeFile(file, "<td>5</td>");
  await assert.rejects(
    compareReferenceSizes(dir, base, head),
    /Invalid head byte count/,
  );
  await fs.rm(file);
  await assert.rejects(compareReferenceSizes(dir, base, head), {
    code: "ENOENT",
  });
});
