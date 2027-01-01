"""Run a repository check with the pinned OpenChrono release."""

import hashlib
import os
import subprocess
import sys
import tempfile
from pathlib import Path

RELEASE = "https://github.com/ChronoAIProject/OpenChrono/releases/download/v0.5.7"
BINARIES = {
    "Linux x86_64": ("openchrono-linux-x86_64",
                     "eb9543e233b06b933bd5e28e1f8d68e277ac1b7e08b24ac7a229aa91830e3d9d"),
    "Darwin arm64": ("openchrono-macos-aarch64",
                     "8c5e597883ddacd0201edc5781a9976a21010a75900869fcd1b51e1014b2649f"),
}


def read_checkout():
    top = subprocess.check_output(["git", "rev-parse", "--show-toplevel"], text=True)
    if Path(top.rstrip("\n")).resolve() != Path(__file__).resolve().parents[1]:
        sys.exit("The scripts must belong to the root of the checked Git worktree")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    changes = subprocess.check_output(["git", "status", "--porcelain", "--untracked-files=normal"])
    if "CHECK_COMMIT" in os.environ:
        if os.environ["CHECK_COMMIT"] != head:
            sys.exit(f"CHECK_COMMIT does not match HEAD {head}")
        if changes:
            sys.exit("CHECK_COMMIT requires a clean tree")
    return head, bool(changes)


def run_check(name, check):
    if len(sys.argv) != 1:
        print(f"usage: scripts/{name}", file=sys.stderr)
        sys.exit(2)
    os.chdir(Path(__file__).resolve().parents[1])
    # Git's local variable list omits configuration overrides and discovery
    # settings. Start Git and all subprocesses in the same checkout context.
    for key in list(os.environ):
        if key.startswith("GIT_"):
            del os.environ[key]
    os.environ["RUSTUP_TOOLCHAIN"] = "1.100.1"
    try:
        head, changed = read_checkout()
        platform = subprocess.check_output(["uname", "-sm"], text=True).strip()
        if platform not in BINARIES:
            print(f"{name} not verified: no pinned OpenChrono for {platform}", file=sys.stderr)
            sys.exit(3)
        asset, expected = BINARIES[platform]
        Path("target").mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="openchrono.", dir="target") as work:
            binary = Path(work).resolve() / "openchrono"
            subprocess.run(["curl", "--proto", "=https", "-fsSL", "--retry", "3",
                            f"{RELEASE}/{asset}", "-o", binary], check=True)
            if hashlib.sha256(binary.read_bytes()).hexdigest() != expected:
                sys.exit(f"SHA-256 mismatch for {asset}")
            binary.chmod(0o700)
            summary = check(binary)
        end, dirty = read_checkout()
        if head != end:
            sys.exit("HEAD changed during the check")
    except subprocess.CalledProcessError as error:
        sys.exit(f"{name} failed: {Path(error.cmd[0]).name} exited with status {error.returncode}")
    except (OSError, ValueError, KeyError) as error:
        sys.exit(f"{name} failed: {error}")
    tree = "changed" if changed or dirty else "clean"
    print(f"check={name} status=passed commit={head} tree={tree}")
    print(*summary, sep="\n")
