const fs = require("node:fs/promises");
const path = require("node:path");
const { describePackageSize } = require("./ci-package-size");

async function compareReferenceSizes(directory, baseSha, headSha) {
  if (
    ![baseSha, headSha].every((revision) => /^[a-f0-9]{40}$/.test(revision))
  ) {
    throw new Error("Expected full base and head commit SHAs");
  }
  const rows = [
    "### Reference package size comparison",
    "",
    `Base \`${baseSha}\` · Head \`${headSha}\``,
    "",
    "| Reference package | Base bytes | Head bytes | Change (bytes) | Head size | Budget | Result |",
    "| --- | ---: | ---: | ---: | ---: | ---: | --- |",
  ];
  for (const profile of [
    "android-aab",
    "android-arm64-apk",
    "ios-reference-ipa",
  ]) {
    const platform = profile.split("-")[0];
    const measurements = [];
    for (const revision of ["base", "head"]) {
      const file = path.join(
        directory,
        `reference-${revision}-${platform}`,
        profile,
      );
      const raw = (await fs.readFile(file, "utf8")).trim();
      if (!/^\d+$/.test(raw))
        throw new Error(`Invalid ${revision} byte count for ${profile}`);
      measurements.push(describePackageSize(profile, Number(raw)));
    }
    const [base, head] = measurements;
    const delta = head.size - base.size;
    rows.push(
      `| ${head.label} | ${base.size} | ${head.size} | ${delta > 0 ? "+" : ""}${delta} | ${head.display} | ${head.limitMiB} MiB | ${head.status} |`,
    );
  }
  return rows.join("\n") + "\n\n";
}

module.exports = { compareReferenceSizes };
if (require.main === module) {
  (async () => {
    const markdown = await compareReferenceSizes(...process.argv.slice(2));
    if (process.env.GITHUB_STEP_SUMMARY)
      await fs.appendFile(process.env.GITHUB_STEP_SUMMARY, markdown);
    process.stdout.write(markdown);
  })().catch((error) => {
    console.error(
      `Reference comparison failed. ${error.code || error.message}`,
    );
    process.exitCode = 1;
  });
}
