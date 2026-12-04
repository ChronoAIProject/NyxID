---
title: Install the CLI
description: Install the nyxid command-line tool on macOS, Linux, or Windows (WSL) and verify it works.
---

The `nyxid` CLI covers every user-facing NyxID operation — services, keys, catalog, nodes, approvals, SSH, MCP, and notifications — plus the `nyxid node` subcommand for running on-premise credential nodes. It is the fastest way to script NyxID and the only surface some workflows need.

## Install (macOS & Linux)

Run the install script, then make sure the binary is on your `PATH`:

```bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/ChronoAIProject/NyxID/main/skills/nyxid/scripts/install.sh)"
export PATH="$HOME/.local/bin:$PATH"
```

The installer uses attested prebuilt binaries for macOS x64/arm64 and Linux x64/arm64. Linux arm64 binaries target Ubuntu 20.04 / `glibc 2.31`, so Jetson-class Ubuntu 20.04 hosts use the prebuilt path instead of compiling locally.

Check the installed release, then [sign in](/docs/cli/getting-started/authenticate#log-in) and [read your first connected profile](/docs/cli/getting-started/first-connection).

```bash
nyxid --version
```

## Custom installation paths

The wrapper installs to `${XDG_DATA_HOME:-$HOME/.local/share}/nyxid/versions/vX.Y.Z/nyxid`
and atomically links `$HOME/.local/bin/nyxid` to that executable. Override either
path independently:

```sh
export NYXID_INSTALL_ROOT="$HOME/tools/nyxid/versions"
export NYXID_ACTIVE_SYMLINK="$HOME/tools/bin/nyxid"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/ChronoAIProject/NyxID/main/skills/nyxid/scripts/install.sh)"
export PATH="$(dirname "$NYXID_ACTIVE_SYMLINK"):$PATH"
```

The script configures the active binary's actual directory in your shell RC file
(bash, zsh, fish, or profile), then verifies that path with `--version`. Existing
symlinks, legacy regular files, and reinstalling the same version are supported.
Keep the overrides set for later updates and `doctor` checks.

The cargo-dist installer runs in private temporary staging with
`NYXID_CLI_UNMANAGED_INSTALL`; it does not write shell RC files or a cargo-dist
receipt. The wrapper controls the final layout and removes staging on exit.
Source fallback happens only for unsupported targets or installer download/run
failure. A successful installer that yields an unusable binary, or a relocation
failure, stops with an error and never starts Rust installation. Source fallback
also ends in the versioned layout and configured active symlink.

See [Network, proxies and TLS](/docs/cli/guides/network) for enterprise CAs,
`HTTPS_PROXY`, and safe login diagnostics. The shell installer itself uses curl's
TLS configuration; `NYXID_CA_CERT` configures the installed CLI.

## Verify

```bash
nyxid --help
```

You should see the top-level command list. If `nyxid` is not found, re-run the `PATH` line above (or open a new terminal).

:::warning
**Windows:** run `nyxid` from a Unix-compatible shell — WSL Ubuntu (recommended) or Git Bash. The raw Windows command prompt is not supported.
:::

## Update

Standalone installations use the built-in updater to activate the latest release in the versioned install layout, then refresh any installed AI skills:

```bash
nyxid update           # update the CLI, then skills
nyxid update --check   # see installed vs. latest without installing
nyxid update --check --json      # machine-readable release and install-source information
nyxid update --list-versions --output json
```

Homebrew/Linuxbrew, global npm/pnpm/yarn, and unmigrated Cargo `~/.cargo/bin`
installations are managed by their package manager. Binary updates, including
version pinning, source builds and rollback, refuse in-place replacement before
acquiring the update lock or contacting GitHub. The refusal names the manager
and prints its exact upgrade command, such as `brew upgrade nyxid`,
`npm update -g @nyxids/cli`, `pnpm update -g nyxid-cli`,
`yarn global upgrade nyxid-cli`, or
`cargo install --git https://github.com/ChronoAIProject/NyxID nyxid-cli --locked --force`.
The package/formula name comes from the installation path or a validated
`NYXID_INSTALL_PACKAGE` override; unrecognized or unsafe names use a safe default.
These examples describe detection and do not announce published Homebrew or npm packages.

`nyxid update --skills-only` refreshes installed AI skills on managed installations
without replacing the binary. When no skills are installed, it succeeds without
a configured base URL or network requests. `--check` and `--list-versions` also remain available.
Add `--json` or `--output json` to checks, version listings, or binary-update
refusals for machine-readable output. Managed-install refusal JSON goes to stdout
with exit code 1 and no stderr output.

To deliberately overwrite a managed binary or migrate a Cargo installation into
the standalone versioned layout, run `nyxid update --force`. Rollback can use
`nyxid update --rollback --force`. `--force` cannot be combined with `--check`,
`--list-versions`, or `--skills-only`. A migrated Cargo symlink that resolves into
the versions root updates normally without `--force`.

Installation wrappers can set `NYXID_INSTALL_MANAGER` to `homebrew` (or `brew`),
`npm`, `pnpm`, `yarn`, or `cargo`. Explicit manager choices take precedence over
path detection, including the versioned-root exemption. `NYXID_INSTALL_MANAGER=none`
(also `unmanaged` or `standalone`) or `NYXID_CLI_UNMANAGED_INSTALL=1` deliberately
bypasses managed-install protection. The latter accepts any nonempty value except
`0`, `false`, `no`, or `off`, ignoring case; it takes precedence over the manager
override. Unknown nonempty manager values fail binary updates and automatic-update
enablement before installation. Empty manager values use path detection.

See [Other commands → update](/docs/cli/reference/others#update) for version pinning, rollback, and source builds.

### Automatic upgrades

Managed installations refuse `auto enable` after TLS/CA validation and print the
package-manager upgrade command. Standalone versioned prebuilt installations on macOS and Linux can opt into verified,
scheduled upgrades:

```bash
nyxid update auto enable --interval-hours 24
nyxid update auto status --json
nyxid update auto hold
nyxid update auto resume
nyxid update auto disable
```

The macOS LaunchAgent or Linux systemd user timer checks eligibility every minute,
without a terminal. The interval is 1 to 720 hours. Sleeping hosts and inactive
user schedulers defer checks; Linux hosts that must run after logout need an
administrator to enable user lingering. Status reports whether the scheduler is
loaded, the next eligible check, version hold, last attempt and result.
`nyxid doctor` also reports the local policy. Ordinary CLI commands do not run
automatic installations.

Automatic upgrades accept stable prebuilt releases with valid GitHub artifact
attestations. They never compile from source or skip verification. Manual updates,
automatic runs, and rollback share one installation lock. Interrupted downloads
or invalid attestations leave the previous binary usable. Controller refresh,
retention cleanup and skills refresh retry if activation succeeded but later work
failed. To request the next due run immediately, use `auto resume` followed by
`auto run` while the policy is enabled.

`nyxid update --rollback` also creates a version hold. It remains held until you
explicitly resume, and a failed rollback with no candidate creates no hold. A
retained `.update-controller` executable manages the scheduler even after rollback
to a release that predates these commands. Use the exact controller path printed
by `auto enable`, for example:

```bash
"$HOME/.local/share/nyxid/versions/.update-controller" update auto status --json
"$HOME/.local/share/nyxid/versions/.update-controller" update auto disable
```

The controller detects its installation root, including custom roots. `disable`
and `enable` recover a malformed policy file; `disable` saves the disabled policy
before removing the scheduler. For controller recovery with a malformed policy
and custom paths, pass `NYXID_INSTALL_ROOT` and `NYXID_ACTIVE_SYMLINK` explicitly.

Skills are refreshed through the installed binary's `ai-setup update` command.
Existing `nyxid node` processes keep their running binary and active proxy/SSH
sessions. Automatic upgrades always defer node adoption. Restart nodes during an
operator-selected maintenance window. Older daemon installations may pin a
versioned executable; migrate each such service once with
`nyxid node daemon install --force --profile NAME` during that maintenance window.
On macOS, `--force` stops the existing process immediately before rewriting its
definition. Pass the original `--config /absolute/config-directory` and
`--log-level LEVEL` when customized; an omitted config reuses saved daemon metadata,
but an omitted log level uses the default. Then start the service with
`nyxid node daemon start --profile NAME`. The new definition uses the stable
installation symlink. The updater retains
versions pinned by existing service definitions in addition to the normal three
retained versions. Unsupported service-definition syntax stops retention cleanup
and is reported; inspect and reinstall that service before retrying.

## Build from source (contributors)

If you are working on NyxID itself rather than just using it, build the CLI from the repository:

```bash
cargo install --path cli
nyxid --help
```

On Linux arm64, install `clang` first or set `CC=clang` for source builds. The CLI dependency graph includes `aws-lc-sys`, which can reject affected GCC versions with the `gcc#95189` compiler guard.

## Next

- [Authenticate](/docs/cli/getting-started/authenticate) — log in and point the CLI at your NyxID instance.
- [Your first connection](/docs/cli/getting-started/first-connection) — connect a service and make a proxied call.
