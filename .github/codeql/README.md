# CodeQL scope and branch baselines

`.github/workflows/codeql.yml` uploads analysis on pushes to both `dev` and
`main`. PRs target `main`, `dev`, or `rollup-*`; the weekly schedule runs on
the default branch, and manual dispatch scans the selected ref. Language
selection can omit Rust only for a successfully detected PR diff with no Rust
inputs. Missing or failed detection includes every language. The existing job
name, matrix, queries, and default per-language SARIF categories are preserved.

## Rust extraction

Every event uses `codeql_rust_scope.py` to append files proven reachable only
with `cfg(test)` to the base config's `paths-ignore`. The module-tree proof in
`codeql_cfg_test_files.py` considers every non-test feature/platform condition;
filenames alone never exclude a file. Uncertain production references retain
all files. Mixed production and inline-test files remain in scope, and the
workflow uploads the generated config and exact exclusion list as artifacts.

Rust CodeQL supports only `build-mode: none`. Its rust-analyzer extractor
performs its own Cargo discovery and enables the `test` cfg by default. The
Analyze step sets `CODEQL_EXTRACTOR_RUST_OPTION_CARGO_CFG_OVERRIDES=-test` to
exclude disabled inline test items while preserving the production file. The
same setting applies to PR and branch analyses. Other cfg flags and features
retain the extractor's defaults, including its all-features analysis.

Issue #3252's non-test scope is enforced by the extractor's cfg override and
the proven file exclusions. An external
`cargo check --workspace --lib --bins --locked` cannot control that scope:
the extractor performs its own discovery, chooses its supported toolchain,
and uses a separate scratch Cargo target directory. Adding an uncached
workspace check duplicates compilation and consumes runner memory, disk and
time without changing the CodeQL database. Cached production compilation
remains in `ci.yml`'s `rust-clippy-dev` and `rust-clippy` gates.

All four matrix languages (`actions`, `javascript-typescript`, `python`, and
`rust`) use `build-mode: none` and extract during Analyze. The workflow needs
no external Cargo check, Rust system-dependency or toolchain setup, or
Autobuild step. The Autobuild action is a no-op with `build-mode: none`.

References:

- [GitHub's Rust build-mode documentation](https://docs.github.com/en/code-security/reference/code-scanning/codeql/build-options-for-compiled-languages#building-rust)
- [Rust extractor options](https://github.com/github/codeql/blob/main/rust/codeql-extractor.yml)
- [Extractor cfg defaults and overrides](https://github.com/github/codeql/blob/main/rust/extractor/src/config.rs)

## Rollout and the legacy analysis category

Merging this workflow into `dev` refreshes `dev`'s baseline. PR scans targeting
`main` cannot refresh `refs/heads/main`; that baseline refreshes after the
workflow reaches `main` and its first push-triggered analysis finishes and
uploads all four languages. Until that happens, release PRs can still report
missing configuration or alerts correlated against the old baseline.

After that upload, inspect `main`'s analyses and the next release PR's separate
**Code scanning results / CodeQL** check. A successful Actions workflow alone
does not establish that GitHub's aggregate check passes. Inspect analyses with:

```sh
gh api --method GET repos/ChronoAIProject/NyxID/code-scanning/analyses \
  -f ref=refs/heads/main --paginate
```

The retired pre-matrix `.github/workflows/codeql.yml:codeql` configuration can
remain stored independently of fresh per-language uploads. If GitHub still
reports it as missing, its outdated analysis requires a separately authorized
cleanup through GitHub's code-scanning configuration UI or analysis API.
This workflow does not delete analyses, dismiss alerts, or change rulesets.
Verify the aggregate check again after any cleanup before recording the legacy
configuration as retired.
