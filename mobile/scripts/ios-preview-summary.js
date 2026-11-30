const { stat } = require("node:fs/promises");
const { IOS_IPA_LIMIT_MIB } = require("./ci-package-size");

async function previousArchive(github, context) {
  const pr = context.payload.pull_request;
  const runs = github.paginate.iterator(github.rest.actions.listWorkflowRuns, {
    ...context.repo,
    workflow_id: "mobile-qa-preview.yml",
    event: "pull_request",
    branch: pr.head.ref,
    per_page: 100,
  });
  for await (const { data } of runs) {
    for (const run of data) {
      if (
        run.id >= context.runId ||
        run.head_repository?.id !== pr.head.repo.id ||
        run.head_branch !== pr.head.ref
      )
        continue;

      const marker = /^\[qa-preview (\d+\.\d+\.\d+) ([1-9]\d{0,8})\]$/m.exec(
        run.head_commit?.message || "",
      );
      if (!marker) continue;
      const [, version, build] = marker;
      const name = `NyxID-PR${pr.number}-${version}-${build}-${run.head_sha.slice(0, 8)}.xcarchive.zip`;
      const {
        data: { artifacts },
      } = await github.rest.actions.listWorkflowRunArtifacts({
        ...context.repo,
        run_id: run.id,
        name,
      });
      const file = artifacts.find(
        (item) =>
          item.name === name &&
          !item.expired &&
          Number.isSafeInteger(item.size_in_bytes) &&
          item.size_in_bytes > 0,
      );
      if (file)
        return { bytes: file.size_in_bytes, version, build, runId: run.id };
    }
  }
  return null;
}

async function reportIosPreview(github, context, core, env = process.env) {
  const { size } = await stat(env.PREVIEW_FILE);
  if (!size) throw new Error("Empty iOS preview archive");
  let change = "First available iOS preview archive for this PR";
  try {
    const previous = await previousArchive(github, context);
    if (previous) {
      const delta = size - previous.bytes;
      const run = `${env.GITHUB_SERVER_URL}/${env.GITHUB_REPOSITORY}/actions/runs/${previous.runId}`;
      change = `${delta > 0 ? "+" : ""}${delta} bytes vs. [${previous.version} (build ${previous.build})](${run}) · ${previous.bytes} bytes`;
    }
  } catch {
    change = "Archive history could not be retrieved";
    core.warning(change);
  }
  const markdown = [
    "### iOS device archive for local signing",
    "",
    "| Field | Value |",
    "| --- | --- |",
    "| Package | Unsigned Xcode archive · iPhone and Apple Watch |",
    `| Version | ${env.APP_VERSION} (build ${env.DEV_IOS_BUILD_NUMBER}) |`,
    `| Application ID | \`${env.DEV_IOS_BUNDLE_ID}\` |`,
    `| API environment | \`${env.DEV_API_BASE_URL}\` |`,
    `| Commit | \`${env.SOURCE_SHA}\` |`,
    `| Archive size | ${(size / 1048576).toFixed(2)} MiB (${size} bytes) |`,
    `| Change from previous archive | ${change} |`,
    `| Size budget | Unbudgeted archive. Signed IPA budget: ${IOS_IPA_LIMIT_MIB} MiB. |`,
    `| Download | [Download the Xcode archive for signing](${env.ARCHIVE_URL}) |`,
    "| Signed IPA size | After local export, open the **iOS signed IPA size** job in the subsequent Mobile PR preview run. |",
    `| SHA-256 | \`${env.ARCHIVE_DIGEST}\` |`,
    "",
  ].join("\n");
  core.info(markdown);
  await core.summary.addRaw(markdown).write();
}

module.exports = { reportIosPreview };
