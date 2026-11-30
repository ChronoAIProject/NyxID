const { test } = require("node:test");
const assert = require("node:assert/strict");
const { mkdtemp, rm, writeFile } = require("node:fs/promises");
const os = require("node:os");
const path = require("node:path");
const { reportIosPreview } = require("./ios-preview-summary");

test("the archive table compares prior archives from the same pull request and reports unavailable history", async (t) => {
  const directory = await mkdtemp(path.join(os.tmpdir(), "preview-table-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const archive = path.join(directory, "NyxID.xcarchive.zip");
  await writeFile(archive, Buffer.alloc(1048576));
  const env = {
    PREVIEW_FILE: archive,
    APP_VERSION: "1.0.7",
    DEV_IOS_BUILD_NUMBER: "65",
    SOURCE_SHA: "a".repeat(40),
    DEV_IOS_BUNDLE_ID: "fun.chrono-ai.nyxid",
    DEV_API_BASE_URL: "https://example.org/api/v1",
    GITHUB_SERVER_URL: "https://github.com",
    GITHUB_REPOSITORY: "owner/repo",
    ARCHIVE_URL: "https://example.org/archive",
    ARCHIVE_DIGEST: "b".repeat(64),
  };
  const context = {
    repo: { owner: "owner", repo: "repo" },
    runId: 10,
    payload: {
      pull_request: { number: 3077, head: { repo: { id: 2 }, ref: "preview" } },
    },
  };
  const base = {
    id: 2,
    head_repository: { id: 2 },
    head_branch: "preview",
    head_sha: "a".repeat(40),
    head_commit: { message: "[qa-preview 1.0.6 64]" },
  };
  const candidates = [
    { ...base, id: 11 },
    { ...base, id: 10 },
    { ...base, id: 9, head_repository: { id: 3 } },
    { ...base, id: 8, head_branch: "different" },
    { ...base, id: 7, head_commit: { message: "normal commit" } },
    { ...base, id: 6 },
    base,
  ];
  const checked = [];
  const github = {
    paginate: {
      async *iterator(endpoint, options) {
        assert.equal(options.workflow_id, "mobile-qa-preview.yml");
        assert.equal(options.event, "pull_request");
        assert.equal(options.branch, "preview");
        yield { data: candidates };
      },
    },
    rest: {
      actions: {
        listWorkflowRuns() {},
        async listWorkflowRunArtifacts({ run_id, name }) {
          checked.push(run_id);
          assert.equal(name, "NyxID-PR3077-1.0.6-64-aaaaaaaa.xcarchive.zip");
          return {
            data: {
              artifacts: [
                { name, size_in_bytes: 1048570, expired: run_id === 6 },
              ],
            },
          };
        },
      },
    },
  };
  const warnings = [];
  let output;
  const core = {
    info() {},
    warning(message) {
      warnings.push(message);
    },
    summary: {
      addRaw(markdown) {
        return {
          write: async () => {
            output = markdown;
          },
        };
      },
    },
  };
  await reportIosPreview(github, context, core, env);
  assert.deepEqual(checked, [6, 2]);
  assert.match(output, /1\.00 MiB \(1048576 bytes\)/);
  assert.match(
    output,
    /\+6 bytes vs\. \[1\.0\.6 \(build 64\)\].*\/actions\/runs\/2\)/,
  );
  assert.match(output, /25 MiB/);
  assert.match(output, /Download the Xcode archive for signing/);
  assert.match(output, /iOS signed IPA size/);
  assert.deepEqual(warnings, []);
  candidates.length = 0;
  await reportIosPreview(github, context, core, env);
  assert.match(output, /First available iOS preview archive/);
  github.paginate.iterator = async function* () {
    throw new Error("service unavailable");
  };
  await reportIosPreview(github, context, core, env);
  assert.match(output, /Archive history could not be retrieved/);
  assert.equal(warnings.length, 1);
});
