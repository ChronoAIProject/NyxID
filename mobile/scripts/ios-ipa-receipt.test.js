const { test } = require("node:test");
const assert = require("node:assert/strict");
const { render } = require("./ios-ipa-receipt");

const receipt = {
  runId: 100,
  commit: "abcde".repeat(8),
  appId: "dev.nyxid.qa",
  watch: false,
  version: "1.2.0",
  build: "2",
  bytes: 22 * 1048576,
  sha256: "d".repeat(64),
  archiveSha256: "f".repeat(64),
};
const report = (input) => render(input, "https://github.com", "test/repo");

test("renders the signed device IPA and the preceding comparable signed IPA", () => {
  const markdown = report({
    ...receipt,
    previous: { version: "1.1.1", build: "1", bytes: 21 * 1048576 },
  });
  assert.ok(markdown.includes("| Package size | 22.00 MiB (23068672 bytes) |"));
  assert.ok(markdown.includes("+1.00 MiB (+1048576 bytes, +4.76%)"));
  assert.ok(markdown.includes("1.1.1 (build 1, 22020096 bytes)"));
  assert.ok(markdown.includes("| Size budget | 25 MiB · Within budget |"));
  const sourceRows = markdown
    .split("\n")
    .filter((row) => row.startsWith("| Source |"));
  assert.deepEqual(sourceRows, [
    `| Source | [GitHub archive run 100](https://github.com/test/repo/actions/runs/100) · \`${receipt.commit}\` |`,
  ]);
  assert.ok(
    report({ ...receipt, bytes: 26 * 1048576 }).includes(
      "25 MiB · Over budget",
    ),
  );
  assert.ok(report(receipt).includes("No previous comparable signed IPA"));
});

test("refuses untyped, unrecognised or Markdown-bearing receipt values", () => {
  for (const patch of [
    { runId: -1 },
    { bytes: 0 },
    { sha256: "abc" },
    { commit: "bad" },
    { watch: "false" },
    { version: "x | unexpected |" },
    { appId: "Qa\\n| cell |" },
    { profile: { udid: "private" } },
    {
      previous: { version: "1.2.0", build: "1", bytes: 123, person: "private" },
    },
  ])
    assert.throws(
      () => report({ ...receipt, ...patch }),
      /Invalid signed IPA receipt/,
    );
});
