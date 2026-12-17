"""Verify a production platform manifest and its GitHub build provenance."""

import json
import os
import re
import subprocess

from deploy_images import DIGEST


def inspect_amd64(role, image, digest, sha):
    if role not in ("backend", "frontend") or not re.fullmatch(DIGEST, digest):
        raise ValueError("Invalid production image")
    info = json.loads(subprocess.check_output([
        "docker", "buildx", "imagetools", "inspect", f"{image}@{digest}",
        "--format", '{"manifest":{{json .Manifest}},"image":{{json .Image}}}',
    ], text=True, timeout=45))
    manifest, platform = info["manifest"], info["image"]
    if manifest["digest"] != digest or manifest["mediaType"] not in (
        "application/vnd.oci.image.manifest.v1+json",
        "application/vnd.docker.distribution.manifest.v2+json",
    ):
        raise ValueError("Expected one image manifest at the requested digest")
    if platform["os"] != "linux" or platform["architecture"] != "amd64":
        raise ValueError("Expected linux/amd64")
    config = platform["config"]
    if config["Labels"]["org.opencontainers.image.revision"] != sha:
        raise ValueError("Image revision mismatch")
    if role == "backend":
        stamps = [v for v in config["Env"] if v.startswith("NYXID_GIT_HASH=")]
        if stamps != [f"NYXID_GIT_HASH={sha[:12]}"]:
            raise ValueError("Backend runtime stamp mismatch")


def verify_image(role, digest, sha, run_id, attempt, *, bundle=None, ref="refs/heads/main"):
    repo = os.environ["GITHUB_REPOSITORY"]
    image = f"ghcr.io/{repo.split('/')[0].lower()}/nyxid/{role}"
    inspect_amd64(role, image, digest, sha)

    origin = f"https://github.com/{repo}"
    signer = f"{origin}/.github/workflows/publish-images.yml@{ref}"
    command = [
        "gh", "attestation", "verify", f"oci://{image}@{digest}", "--repo", repo,
        "--cert-identity", signer, "--source-ref", ref, "--source-digest", sha, "--format", "json",
    ]
    # At build time verify the action's own bundle without waiting for API indexing.
    # During rollback retrieve the signed attestations independently from GitHub.
    if bundle is not None:
        if not bundle:
            raise ValueError("Missing attestation bundle")
        command.extend(["--bundle", bundle])
    results = json.loads(subprocess.check_output(command, text=True, timeout=60))
    expected = [{"name": image, "digest": {"sha256": digest.removeprefix("sha256:")}}]
    prefix = f"{origin}/actions/runs/{run_id}/attempts/"
    matches = []
    for result in results:
        verified = result["verificationResult"]
        invocation = verified["signature"]["certificate"]["runInvocationURI"]
        if not invocation.startswith(prefix):
            continue
        # Re-running failed jobs can retain a successful build from this run.
        producer = invocation[len(prefix):]
        if (not re.fullmatch("[1-9][0-9]*", producer) or int(producer) > attempt
                or (bundle is not None and int(producer) != attempt)
                or verified["statement"]["subject"] != expected):
            raise ValueError("Unexpected attestation for this run")
        matches.append(invocation)
    if len(matches) != 1:
        raise ValueError("Expected one attestation from this publish run")


def main():
    role, digest = os.environ["COMPONENT"], os.environ["DIGEST"]
    verify_image(role, digest, os.environ["GITHUB_SHA"], int(os.environ["GITHUB_RUN_ID"]),
                 int(os.environ["GITHUB_RUN_ATTEMPT"]), bundle=os.environ["BUNDLE"],
                 ref=os.environ["GITHUB_REF"])
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print(f"{role}={digest}", file=output)


if __name__ == "__main__":
    main()
