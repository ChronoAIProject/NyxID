const { createHash } = require("node:crypto");
const {
  qaApiOrigin,
} = require("../../../mobile/scripts/check-qa-endpoints.js");

const dispatcher = ".github/workflows/mobile-qa.yml";

function recordName({ QA_PROFILE, QA_APP_ID, QA_API_URL }) {
  const identity = [QA_PROFILE, QA_APP_ID, qaApiOrigin(QA_API_URL)];
  const key = createHash("sha256")
    .update(JSON.stringify(identity))
    .digest("hex");
  return `mobile-qa-size-${key}`;
}

async function findPrevious(github, context, name) {
  const { id: repositoryId, default_branch: branch } =
    context.payload.repository;
  const artifacts = await github.paginate(
    github.rest.actions.listArtifactsForRepo,
    {
      ...context.repo,
      name,
      per_page: 100,
    },
  );
  const candidates = artifacts
    .filter((artifact) => {
      const run = artifact.workflow_run;
      return (
        artifact.name === name &&
        !artifact.expired &&
        Date.parse(artifact.expires_at) > Date.now() &&
        run?.repository_id === repositoryId &&
        run.head_repository_id === repositoryId &&
        run.head_branch === branch &&
        run.id < context.runId
      );
    })
    .sort((a, b) => b.workflow_run.id - a.workflow_run.id || b.id - a.id);

  for (const artifact of candidates) {
    // Artifacts from same-repo PRs and other workflows can have identical names.
    const { data: run } = await github.rest.actions.getWorkflowRun({
      ...context.repo,
      run_id: artifact.workflow_run.id,
    });
    if (
      run.event === "workflow_dispatch" &&
      run.head_branch === branch &&
      run.repository?.id === repositoryId &&
      run.head_repository?.id === repositoryId &&
      [
        dispatcher,
        `${dispatcher}@${branch}`,
        `${dispatcher}@refs/heads/${branch}`,
      ].includes(run.path)
    ) {
      return artifact;
    }
  }
  return null;
}

module.exports = { findPrevious, recordName };
