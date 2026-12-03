const assert = require("node:assert/strict");
const { test } = require("node:test");
const { recordName, findPrevious } = require("./history.cjs");

const env = {
  QA_PROFILE: "ios-ipa",
  QA_APP_ID: "fun.chronoai.nyxid",
  QA_API_URL: "https://staging.chronoai.fun/api/v1",
};
const context = {
  repo: { owner: "org", repo: "project" },
  runId: 100,
  payload: { repository: { id: 123, default_branch: "dev" } },
};
const expires = new Date(Date.now() + 86400000).toISOString();
const dispatcher = ".github/workflows/mobile-qa.yml";

function artifact(id, extra = {}) {
  return {
    name: recordName(env),
    id: id * 10,
    expired: false,
    expires_at: expires,
    workflow_run: {
      id,
      repository_id: 123,
      head_repository_id: 123,
      head_branch: "dev",
    },
    ...extra,
  };
}

function fakeApi(artifacts, runData = {}) {
  const inspected = [];
  const actions = {
    listArtifactsForRepo() {},
    async getWorkflowRun({ owner, repo, run_id }) {
      assert.deepEqual({ owner, repo }, context.repo);
      inspected.push(run_id);
      const extra = runData[run_id];
      if (extra instanceof Error) throw extra;
      return {
        data: {
          event: "workflow_dispatch",
          path: dispatcher,
          head_branch: "dev",
          repository: { id: 123 },
          head_repository: { id: 123 },
          ...extra,
        },
      };
    },
  };
  return {
    inspected,
    rest: { actions },
    async paginate(endpoint, params) {
      assert.equal(endpoint, actions.listArtifactsForRepo);
      assert.deepEqual(params, {
        ...context.repo,
        name: recordName(env),
        per_page: 100,
      });
      return artifacts;
    },
  };
}

test("history name follows the app, profile and API origin", () => {
  const name = recordName(env);
  assert.equal(
    recordName({ ...env, QA_API_URL: "https://staging.chronoai.fun/v2" }),
    name,
  );
  assert.notEqual(
    recordName({ ...env, QA_API_URL: "https://sandbox.chronoai.fun/api/v1" }),
    name,
  );
  assert.notEqual(recordName({ ...env, QA_APP_ID: "com.example.qa" }), name);
  assert.notEqual(
    recordName({ ...env, QA_PROFILE: "android-arm64-apk" }),
    name,
  );
});

test("ignores self, future, expired and foreign artifacts; checks the producing run", async () => {
  const entries = [
    artifact(88),
    artifact(101),
    artifact(100),
    artifact(99, { expired: true }),
    artifact(98, { expires_at: "2000-01-01T00:00:00Z" }),
    artifact(97, {
      workflow_run: {
        id: 97,
        repository_id: 123,
        head_repository_id: 900,
        head_branch: "dev",
      },
    }),
    artifact(96, { name: "different-key" }),
    artifact(95),
    artifact(94),
    artifact(93),
    artifact(92),
    artifact(91),
    artifact(90),
    artifact(89),
    artifact(89, { id: 891 }),
  ];
  const api = fakeApi(entries, {
    95: { event: "pull_request" },
    94: { path: ".github/workflows/other.yml" },
    93: { head_branch: "topic" },
    92: { repository: { id: 999 } },
    91: { head_repository: { id: 555 } },
    90: { path: dispatcher + "@refs/heads/topic" },
    89: { path: dispatcher + "@refs/heads/dev" },
  });
  const previous = await findPrevious(api, context, recordName(env));
  assert.equal(previous.id, 891);
  assert.deepEqual(api.inspected, [95, 94, 93, 92, 91, 90, 89]);
});

test("no prior dispatch starts history, API failures propagate", async () => {
  const none = await findPrevious(fakeApi([]), context, recordName(env));
  assert.equal(none, null);
  await assert.rejects(
    findPrevious(
      fakeApi([artifact(98)], { 98: new Error("rate limited") }),
      context,
      recordName(env),
    ),
    /rate limited/,
  );
});
