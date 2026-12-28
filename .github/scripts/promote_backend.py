"""Prepare a main backend build using the server from an identical dev tree."""

import os
import re
import subprocess
from pathlib import Path

from ci_gate_reuse import GitHubApi, newest_completed_successful_run
from production_images import inspect_amd64


SERVER_COPY = "COPY --from=builder /build/target/release/nyxid-server /usr/local/bin/nyxid-server"


def dev_digest(api, repository, commit):
    runs = api(f"repos/{repository}/actions/workflows/publish-dev-images.yml/runs"
               f"?event=push&branch=dev&head_sha={commit}&per_page=100")
    run = newest_completed_successful_run(runs["workflow_runs"], commit)
    if (not run or run["event"] != "push" or run["head_branch"] != "dev"
            or run["path"] != ".github/workflows/publish-dev-images.yml"
            or run["repository"]["full_name"] != repository
            or run["head_repository"]["full_name"] != repository):
        raise ValueError("No trusted dev push")
    run_id, attempt = run["id"], run["run_attempt"]
    if type(run_id) is not int or type(attempt) is not int or min(run_id, attempt) < 1:
        raise ValueError("Invalid dev attempt")

    # Read only GitHub's artifact metadata. Never extract a dev archive on main.
    artifacts = api(f"repos/{repository}/actions/runs/{run_id}/artifacts?per_page=100")
    prefix = f"dev-backend-{attempt}-"
    record, = [item for item in artifacts["artifacts"] if item["name"].startswith(prefix)]
    digest = record["name"][len(prefix):]
    if record["expired"] is not False or not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("Invalid dev digest")
    return f"sha256:{digest}"


def dev_commits(api, repository, commit, tree):
    """The rollup's own commit, then the merge that brought this exact tree to dev."""
    yield commit
    for item in api(f"repos/{repository}/commits?sha=dev&per_page=100"):
        merged = [parent["sha"] for parent in item["parents"][1:]]
        if item["commit"]["tree"]["sha"] == tree and commit in merged:
            yield item["sha"]


def promoted_recipe(recipe, image, digest):
    if recipe.splitlines().count(SERVER_COPY) != 1:
        raise ValueError("Unexpected backend Dockerfile")
    # Keep the credential page, runtime stamp and all other stages on main.
    # BuildKit prunes the Rust stages when the last COPY no longer needs them.
    return recipe.replace(SERVER_COPY,
                          f"COPY --from={image}@{digest} /usr/local/bin/nyxid-server /usr/local/bin/nyxid-server")


def prepare(repository, sha, api):
    head, tree, _, commit = subprocess.check_output(
        ["git", "show", "-s", "--format=%H %T %P", "HEAD"], text=True, timeout=15
    ).split()
    if head != sha or not re.fullmatch("[0-9a-f]{40}", commit):
        raise ValueError("Expected the main merge commit")
    parent_tree = subprocess.check_output(
        ["git", "rev-parse", f"{commit}^{{tree}}"], text=True, timeout=15
    ).strip()
    if tree != parent_tree:
        raise ValueError("Different dev tree")

    image = f"ghcr.io/{repository.split('/')[0].lower()}/nyxid/backend"
    for source in dev_commits(api, repository, commit, tree):
        try:
            digest = dev_digest(api, repository, source)
            break
        except ValueError:
            continue
    else:
        raise ValueError("No dev build of this tree")
    inspect_amd64("backend", image, digest, source)
    recipe = promoted_recipe(Path("backend/Dockerfile").read_text(), image, digest)
    Path(os.environ["RUNNER_TEMP"], "Dockerfile.backend").write_text(recipe)
    print(f"Using server from dev {source} at {image}@{digest}")


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    try:
        prepare(repo, os.environ["GITHUB_SHA"], GitHubApi(repo))
    except Exception as exc:
        print(f"::notice::Dev backend unavailable ({type(exc).__name__}). Building from source.")
    else:
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            print("verified=true", file=output)


if __name__ == "__main__":
    main()
