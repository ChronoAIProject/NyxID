# Contributing to NyxID

Thank you for your interest in contributing to NyxID. This guide covers the development workflow, coding conventions, and quality expectations for the project.

---

## Table of Contents

- [Code of Conduct](#code-of-conduct)
- [Getting Started](#getting-started)
- [Development Workflow](#development-workflow)
- [Architecture Rules](#architecture-rules)
- [Backend Conventions](#backend-conventions)
- [Frontend Conventions](#frontend-conventions)
- [Security Requirements](#security-requirements)
- [Testing](#testing)
- [Commit Messages](#commit-messages)
- [Pull Requests](#pull-requests)
- [Documentation](#documentation)
- [Resources](#resources)

---

## Code of Conduct

Be respectful, constructive, and inclusive. Harassment, discrimination, and bad-faith behavior are not tolerated. We are all here to build something useful together.

---

## Getting Started

### Prerequisites

| Tool       | Version   | Purpose                              |
|------------|-----------|--------------------------------------|
| Rust       | 1.85+     | Backend and node-agent compiler      |
| Node.js    | 20+       | Frontend build tooling               |
| MongoDB    | 8.0       | Primary database                     |
| Docker     | 24+       | Run MongoDB and Mailpit via Compose  |

### Local Setup

```bash
# Clone the repository
git clone https://github.com/ChronoAIProject/NyxID.git
cd NyxID

# Copy environment template and generate an encryption key
cp .env.example .env
openssl rand -hex 32  # Paste output as ENCRYPTION_KEY in .env

# Start infrastructure (MongoDB on 27018, Mailpit on 8025)
docker compose up -d

# Start the backend (auto-generates RSA keys in dev mode)
cargo run-server

# In a separate terminal, start the frontend
cd frontend && npm install && npm run dev
```

The backend starts on `http://localhost:3001`, frontend on `http://localhost:3000`, and Mailpit web UI on `http://localhost:8025`.

### Pre-Commit Hook

Install the pre-commit hook to catch formatting and lint issues before they reach CI:

```bash
ln -sf ../../scripts/pre-commit .git/hooks/pre-commit
```

The hook runs `cargo fmt --check`, `cargo clippy`, and `eslint` on staged files. It only checks the relevant tool when files of that type are staged.

### Verify

```bash
curl http://localhost:3001/health
# {"status":"ok","version":"0.2.0"}
```

---

## Development Workflow

1. **Fork and clone** the repository
2. **Create a feature branch** from `dev`: `git checkout -b feature/your-feature dev`
3. **Make your changes**, following the conventions below
4. **Run tests and lint** before committing (see [Testing](#testing))
5. **Commit** using [conventional commit messages](#commit-messages)
6. **Push** your branch and open a pull request against `dev`

### Continuing work in another tab

Git worktrees share commits and fetched branches. Each worktree has its own
checked-out files, including uncommitted edits. When handing off a change that
has been tested, commit the files that produced that result, push the branch,
and include its remote branch and commit in the handoff.

For a follow-up to an open PR, fetch the PR branch and start the new worktree
at its latest commit. After the PR lands, start follow-ups from the updated
`origin/dev`. Check the diff against the handoff commit before testing so the
review covers just the intended addition.

### Local Rust iteration

Run these Cargo aliases from the repository root:

| Task | Backend | CLI / node agent |
| --- | --- | --- |
| Check types and borrows without generating an executable | `cargo check-server` | `cargo check-cli` |
| Build an executable for local use | `cargo build-server` | `cargo build-cli` |
| Build if needed and run | `cargo run-server` | `cargo run-cli -- --help` |

The aliases select `nyxid` / `nyxid-server` or `nyxid-cli` / `nyxid` explicitly
and pass `--locked`. Bare `cargo build` at the virtual workspace root selects
all workspace members. Use the relevant check command for edit-time validation.
If an executable is already needed, use build/run directly: they also check the
code, so immediately running check followed by build adds duplicate work.
Ordinary Cargo options still work, for example
`cargo check-server --features gcp-kms` and `cargo build-cli --timings`.
Application arguments follow `--`, as in `cargo run-cli -- node --help`.

Within one task, run heavyweight Cargo checks, tests and builds sequentially
using the same target directory. Concurrent invocations share Cargo locks;
opening another target directory to bypass that wait recompiles dependencies
and adds memory/disk pressure. Keep independent worktrees isolated, reuse each
active task's existing target, and avoid `cargo clean` during normal iteration.
For disk cleanup, prefer completed tasks' owned targets after their compilers
and running binaries have stopped. Keep the toolchain, features and compiler
flags consistent between iterations so Cargo can reuse compatible artifacts.

The aliases inherit local Cargo settings; they do not set profiles, job counts,
features, toolchains or target directories. If local configuration disables
incremental compilation, `CARGO_INCREMENTAL=1 cargo build-cli --timings` is an
opt-in experiment for repeated small CLI edits. Measure a cold build, an unchanged
repeat and a representative source edit before retaining it: the first build
creates the graph, which costs disk and memory. Backend test graphs have
[measured tradeoffs](docs/CI_PERFORMANCE.md#eight-commit-incremental-replay), so
turning incremental on globally is not a universal speed fix. Likewise,
`CARGO_PROFILE_DEV_DEBUG=0 cargo build-server --timings` trades debug information
for potentially cheaper builds; keep the setting consistent if chosen.

These shortcuts do not replace the full test, all-targets Clippy, KMS, coverage
or release gates described below. They reduce unnecessary local work, not the
compiler cost of a required full backend build; no fixed speedup is promised.

### Branch Naming

| Prefix      | Use Case                        |
|-------------|---------------------------------|
| `feature/`  | New features                    |
| `fix/`      | Bug fixes                       |
| `refactor/` | Code restructuring              |
| `docs/`     | Documentation only              |
| `test/`     | Adding or fixing tests          |
| `chore/`    | Tooling, CI, dependencies       |

---

## Architecture Rules

NyxID follows a strict layered architecture. Understand these boundaries before contributing.

### Backend Layers

```
handlers/ --> services/ --> models/
```

- **models/** -- Plain structs with serde derive macros and a `COLLECTION_NAME` constant. No business logic.
- **services/** -- Business logic. Takes `&mongodb::Database` and `&str` for IDs. No HTTP types.
- **handlers/** -- HTTP layer only. Converts `AuthUser.user_id` (Uuid) to `String` before calling services. Uses **dedicated response structs** -- never serialize model structs directly to API responses.
- **crypto/** -- Cryptographic operations (JWT, AES, password hashing, token generation).
- **mw/** -- Axum middleware (auth extraction, rate limiting, security headers).
- **errors/** -- Centralized error types (`AppError` enum with `thiserror`).

### Adding a New Endpoint

1. Define request/response types in `handlers/<module>.rs`
2. Implement business logic in `services/<module>.rs`
3. Register the route in `routes.rs`
4. Add audit logging where appropriate

---

## Backend Conventions

### MongoDB Model Rules

These are critical -- incorrect serialization silently breaks data persistence:

- **NEVER** use `#[serde(skip_serializing)]` on model fields -- it prevents `insert_one(&struct)` from storing them
- **ALWAYS** use `#[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]` on `DateTime<Utc>` fields
- For `Option<DateTime<Utc>>`, use the custom `bson_datetime::optional` helper (in `models/bson_datetime.rs`)
- IDs are UUID v4 stored as strings in MongoDB `_id` fields
- Each model must have a `const COLLECTION_NAME: &str` constant

### Error Handling

Use the `AppError` enum and `AppResult<T>` type alias:

```rust
fn my_handler() -> AppResult<Json<MyResponse>> {
    // AppResult<T> = Result<T, AppError>
}
```

Error variants map to HTTP status codes and numeric error codes (1000-3002, 7000, 8000-8003). Internal and database errors must never leak details to clients.

### Rust Style

- Use `thiserror` for error types
- Prefer `&str` over `String` in service function parameters
- Keep handler functions thin -- delegate logic to services
- All key material must use `Zeroizing` wrappers
- All `Debug` impls on sensitive types must redact secrets

---

## Frontend Conventions

- **Validation**: Zod schemas in `schemas/` directory, one file per domain
- **Forms**: React Hook Form with `@hookform/resolvers/zod`
- **Server state**: TanStack Query hooks in `hooks/`, one file per domain
- **Client state**: Zustand store (`stores/auth-store.ts`)
- **UI components**: Radix UI + shadcn/ui pattern (`components/ui/`)
- **Routing**: TanStack Router with type-safe route params
- **No `console.log`** in production code

### File Organization

- Many small files over few large files (200-400 lines typical, 800 max)
- Organize by feature/domain, not by type
- Extract reusable components into `components/shared/`

### CLI Wizard Bundle

The CLI embeds a React-based wizard UI (`cli/src/wizard/assets/index.html`) into its binary via `rust_embed`, so `cargo build -p nyxid-cli` does not need a Node toolchain. The bundle is a **committed prebuilt artifact** — if you edit any file the wizard pulls in (`frontend/src/components/cli-wizard/**`, any `components/ui/` primitive or `hooks/`, `lib/`, `schemas/`, `stores/`, `pages/cli-pair/` file the wizard imports, `frontend/wizard.html`, `frontend/vite.wizard.config.ts`, or `frontend/package-lock.json`), rebuild the bundle and commit the result in the same PR:

```bash
npm --prefix frontend run build:wizard
git add cli/src/wizard/
```

`build:wizard` now copies the built bundle into `cli/src/wizard/assets/index.html`, writes the module-graph manifest to `cli/src/wizard/bundle-meta/index.manifest`, and a source-closure hash to `cli/src/wizard/bundle-meta/index.hash`. All three files must be committed.

Freshness is enforced by the `wizard_bundle_is_fresh` integration test in `cli/tests/wizard_bundle_freshness.rs`, which runs as the dedicated **CLI Wizard Bundle Freshness** CI job and on `cargo test -p nyxid-cli --test wizard_bundle_freshness` locally. The test re-hashes the current source closure from the committed manifest and compares against the committed hash — no npm install or vite rebuild is needed. The hash covers every file Vite traversed at build time (so transitive imports like `components/ui/button.tsx` are caught automatically) plus `frontend/package-lock.json`, `frontend/vite.wizard.config.ts`, `frontend/wizard.html`, `frontend/vite-plugins/wizard-manifest.ts`, and `.node-version`.

---

## Security Requirements

All contributions must pass these checks before merge:

- [ ] No hardcoded secrets (API keys, passwords, tokens) -- use environment variables
- [ ] All user inputs validated (Zod on frontend, service-level validation on backend)
- [ ] No SQL/NoSQL injection vectors (use parameterized queries)
- [ ] No XSS vectors (sanitized HTML, proper escaping)
- [ ] Authentication and authorization verified on all protected endpoints
- [ ] Error messages do not leak internal details (database errors, stack traces)
- [ ] Sensitive data encrypted at rest (use the existing `crypto/aes.rs` envelope encryption)
- [ ] Rate limiting applied to new endpoints where appropriate

If your change touches authentication, encryption, or credential handling, it will receive extra scrutiny during review.

---

## Testing

### Running Tests

Plain Cargo builds watch this worktree's Git HEAD and HEAD reflog, so unchanged
builds remain fresh and commits, checkouts, resets, rebases and pulls refresh
the embedded identity without reacting to another worktree's branch updates.
The build scripts resolve relative `git rev-parse --git-path` results themselves;
this also works with Git 2.25 in the Focal release container.
If a Git worktree has neither a HEAD reflog nor a loose branch ref, the build
script reruns on every invocation until it can watch one of those files.
This keeps stamps current when reflogs are disabled and the branch is packed.
If Git cannot return the reflog path, a deliberately missing sentinel forces
the same rerun behavior without failing the build.
Source archives and Docker contexts without Git emit no Git watch.
The local `-dirty` suffix is sampled when the build script runs, so it reflects
the tree at the last HEAD movement or other build-script rerun; it is not
recomputed for every Cargo invocation. Release and image artifacts are
unaffected because they use fresh checkouts or explicit/runtime Git stamps.

The pre-commit hook remains a lint hook, not the full validation gate: tests,
KMS feature builds, coverage, frontend checks, and image validation are separate
checks. See [CI build measurements](docs/CI_PERFORMANCE.md) for costs and commands.

CI compiles ordinary and instrumented backend archives with `CARGO_INCREMENTAL=0`;
the eight-commit replay found nearly cold compile times and higher memory use in
five cases. Other graph readers disable incremental on cache misses, while their
warm jobs produce graphs; this CI policy does not change local Cargo defaults.

The backend CI archive build preserves instrumented compiler artifacts but clears
raw coverage counters. Reports take their object list from the current nextest
archive, and a regression fixture compares this cached path against a clean
report after deleting source and renaming a test binary. Do not add `--no-clean`
to ordinary directory-scanning coverage reports: those can include stale objects.

The full backend suite needs a dedicated, ephemeral MongoDB 8 replica set. It
creates and drops a database per DB-backed test, so start that test-only mongod
with `minSnapshotHistoryWindowInSeconds=0`; MongoDB's 300-second default retains
dropped WiredTiger idents and file descriptors long enough to exhaust a full
run. This is a server-wide parameter: do not set it on a shared development,
staging, or production MongoDB.

The test Compose override keeps the data and journal on tmpfs, caps WiredTiger
at 2 GiB, and enables the MongoDB fault commands used by the uncertain-write
test. The 8 GiB data limit is a ceiling, not a reservation. Use a dedicated
project and loopback port; this override is only for disposable test data.

```bash
export NYXID_TEST_MONGODB_PORT=27019
docker compose -p nyxid-tests -f docker-compose.yml -f docker-compose.test.yml up -d mongodb
docker compose -p nyxid-tests -f docker-compose.yml -f docker-compose.test.yml exec -T mongodb \
  mongosh --port "$NYXID_TEST_MONGODB_PORT" --quiet --eval \
  "rs.initiate({_id:'rs0',members:[{_id:0,host:'127.0.0.1:$NYXID_TEST_MONGODB_PORT'}]})"
export NYXID_TEST_DATABASE_URL="mongodb://127.0.0.1:$NYXID_TEST_MONGODB_PORT/?replicaSet=rs0&directConnection=true"
```

Wait until `db.hello().isWritablePrimary` is `true` before starting the suite.
Set `NYXID_TEST_MONGODB_PORT` and use another project name for concurrent runs.
The container listens on the same port it publishes and advertises, so tests
that exercise replica discovery can reconnect to the advertised member.
CI uses the same tmpfs, cache, snapshot-window and fault-command settings.
Remove the test container and project volumes after testing:

```bash
docker compose -p nyxid-tests -f docker-compose.yml -f docker-compose.test.yml down -v
```

Database setup shares one 90-second readiness deadline across ping, a unique
probe write, and initial run-lease publication. A busy shared mongod can recover
after the former five-second probe limit; the original operation waits within
this budget without retrying the test. Errors still fail immediately, a server
that remains unavailable fails at the deadline, and an explicit URI never falls
back to another server. Heartbeat, stale-sweep, and cleanup fencing retain their
separate short deadlines.

If readiness fails, inspect the reported phase and elapsed time alongside the
`resources-backend-test` artifact and the job's MongoDB diagnostics. Clustered
setup failures alone do not establish the cause of a server stall. Preserve
these diagnostics and fix recurring setup failures instead of repeatedly
rerunning the full workflow or adding test retries.

```bash
# Backend unit tests
cargo test

# Backend tests with all features (including KMS providers)
cargo test --all-features

# Node agent tests
cargo test -p nyxid-cli

# Frontend tests
cd frontend && npm run test

# Frontend lint
cd frontend && npm run lint

# Frontend type check + build
cd frontend && npm run build
```

### Test Expectations

- All new backend logic should have corresponding unit tests
- All new frontend components should have tests where behavior is non-trivial
- Existing tests must not break -- if a test fails, fix the implementation, not the test (unless the test itself is wrong)
- Frontend linting must pass with zero errors

---

## Commit Messages

Use [Conventional Commits](https://www.conventionalcommits.org/):

```
<type>: <description>

<optional body>
```

| Type       | Use Case                                   |
|------------|--------------------------------------------|
| `feat`     | New feature                                |
| `fix`      | Bug fix                                    |
| `refactor` | Code restructuring (no behavior change)    |
| `docs`     | Documentation only                         |
| `test`     | Adding or fixing tests                     |
| `chore`    | Tooling, CI, dependencies                  |
| `perf`     | Performance improvement                    |

Keep the subject line under 72 characters. Use the body for context on *why* the change was made, not *what* was changed (the diff shows that).

---

## Pull Requests

### Before Opening a PR

- [ ] All tests pass locally (`cargo test`, `npm run test`, `npm run lint`)
- [ ] No new compiler warnings (`cargo build` is clean)
- [ ] Your branch is rebased on the latest `dev`
- [ ] Commit history is clean (squash fixup commits)

### PR Description

Include:
- **Summary**: What changed and why (1-3 bullet points)
- **Test plan**: How you verified the changes work

### CI Checks

Open feature and fix PRs against `dev`. Two required checks protect both branches.
**CI Pipeline** collects the correctness jobs. **Main Merge Guard** accepts any
head into `dev`. For PRs into `main`, it accepts this repository's `dev` branch,
a dated release branch on `dev`'s history, or a hotfix from current `main`
that carries no unreleased `dev` commits. See [Releasing to production](docs/DEPLOYMENT.md#releasing-to-production).
GitHub runs the guard from the repository's default branch on `pull_request_target`,
including when a PR changes its base branch.

| Gate | Checks |
| --- | --- |
| PR into `dev` | CI helper tests and workflow permissions. Changed paths select Rust formatting and library/binary Clippy, Google Permissions, CLI tests, wizard freshness, frontend lint/build and all frontend tests in five shards, Mobile, SDK, plugin validators and Oracle Worker Test. The Claude repository-size check runs on every PR. CI configuration changes select every fast check. |
| Push to `dev` | Full suite across all paths, including all-targets Clippy, backend tests, coverage thresholds, KMS feature builds, Machine Container E2E, backend image inputs and the release image build. The frontend also builds its Docker inputs. Publish Dev Images finishes the running image pair and keeps one pending pair. After both images succeed, it advances staging in Git ancestry order, backend first, and verifies both commits. |
| Release PR into `main` | Full suite across all paths, including PR coverage comparisons. Wait for the required checks and choose **Create a merge commit**. A push to `main` starts Publish Images. |

A test-only Rust compile error or Clippy lint can first surface on the full
`dev` push. Check that run on the commit in Actions when preparing a release.
The release PR runs its own full gate before promotion. After `dev` becomes
the default branch, GitHub closes issues linked with `Closes #N` when the
feature PR merges into `dev`.

CodeQL selects languages inside its workflow with an uncapped Git diff, so
large PRs cannot skip Rust because of GitHub's 300-file workflow filter or
3,000-file REST listing limit. Only a successful, explicit no-Rust result
omits Rust. All non-PR scans retain full scope under the historical categories.
Test-file alerts excluded from a scoped PR can appear fixed in that PR's view;
their default-branch state is unchanged. The CodeQL job only generates its
config; helper tests run once in CI's Detect Changes job.

For this CI optimization, use the [GitHub Actions confirmation checklist](docs/CI_PERFORMANCE.md#github-actions-confirmation-checklist)
for the exact checks before merge and those requiring main, schedule or tagged
release runs after merge.

Wait for both required checks before merging. If a check fails, fix the issue locally and push -- the workflow re-runs automatically.

Backend test and coverage builds use `CARGO_PROFILE_TEST_DEBUG=line-tables-only`
for source locations without full variable/type debug information. Local
measurements found faster compilation but not lower peak RSS; see the build
measurements above. Each mode compiles
one archive, then runs eight isolated shards with one MongoDB per runner.
Inventory verification checks that every expected test ran exactly once across
the shards; coverage profiles are merged before enforcing the existing threshold.
When a runner exits with code 143 during compilation, inspect the last completed
step before treating it as a test failure. Repeated shutdowns at the same compile
stage need a build-resource correction rather than repeated full-workflow retries.

The CI profile schedules the capacity-wait heartbeat, trigger grace deadline/recovery,
lost-session recovery, stream-bound, and bounded analytics admission tests alone
within each shard to keep concurrent database creation and cleanup out of their
timing windows. The profile and reusable workflow are included in the coverage
fingerprint. Base coverage reuses an exact-commit published report when available;
it is informational and does not rerun the base suite.
The reusable backend workflow sets `RUST_MIN_STACK=8388608` (8 MiB) for ordinary
and instrumented native journeys. Archive builds have a 90-minute budget;
execution shards have 60 minutes. Tests retain the CI profile's five-minute deadline and one retry; every
retried test is named in the job summary, and a second failure fails the run.

For failed backend runs, open the verification job summary or download
`backend-test-diagnostics` / `backend-coverage-diagnostics` (retained for 14 days).
These contain available shard JUnit reports, failures/retries/skips, missing
reports and the slowest cases; completeness and coverage remain separate gates.
See the [CI stability follow-up](docs/plans/2026-10-22-ci-load-sensitive-tests.md)
for focused reproduction commands and cache changes, and
[service history](docs/SERVICE_HISTORY.md#writer-inventory-and-exclusions)
for the credential usage/edit timestamp contract.

### Rollup Health Triage

Rollup-health watchdog issues are incident-routing records, not a second source
of CI truth. The rollup PR checks, annotations, and uploaded artifacts remain
authoritative for whether integration is blocked.

When a rollup-health issue is opened, keep the repair scoped to the failing
check evidence:

- Record the rollup PR, head SHA, failed check names, red-start time, and any
  immutable artifact or log link used for diagnosis.
- Reproduce the failing job locally with the same package-level commands where
  possible, then fix the smallest contract break that restores the check.
- Open or keep a separate issue only when it adds ownership or durable work that
  the rollup PR status cannot carry: cross-package coordination, runbook
  updates, owner routing, bisect/revert tracking, or automation follow-up.
- If the same rollup-health class recurs for a third time in a quarter, the next
  repair must include either a class-level guardrail/runbook update or an
  explicit recurrence waiver explaining why a one-off fix is still the right
  boundary.

### Review Process

- Feature and fix PRs target `dev`. Release PRs promote the reviewed snapshot into `main`.
- At least one approval is required before merge
- All CI checks must pass (see above)
- Security-sensitive changes require explicit security review
- Merge branch-sync PRs with **Create a merge commit**. Squashing drops the
  merged branch's ancestry, so GitHub can still report the same conflicts.

---

## Documentation

- Update the governing spec in the same PR as the code, and name the sections you changed in the PR
  description (or write "Spec impact: none"). The rules are in [`AGENTS.md`](AGENTS.md)
  ("Specs: keep them current as you work").
- One place per fact: change a fact in its governing spec and link to it from `docs/API.md`,
  `docs/ARCHITECTURE.md` or `README.md` rather than restating it. New endpoints still get a `docs/API.md` entry.
- Edit specs in place, in present tense; history belongs in git and PR descriptions.
- Update `README.md` if you add new features visible to users.
- Do **not** create new documentation files unless the feature is significant enough to warrant a standalone guide.

### In-Code Documentation

- Add comments only where the logic is non-obvious
- Do not add boilerplate docstrings to every function
- Do not add `// removed` comments for deleted code -- just delete it

---

## Releases

To promote staging to production, run `scripts/cut-release.sh --dry-run` from
your checkout with your own `gh` login. The preview shows the commit reported
by both staging services, the UTC branch name and the PR contents. Run
`scripts/cut-release.sh` to create the branch and open the PR into `main`.
Later merges into `dev` leave the snapshot fixed while reviewers and CI check it.

Use `--commit <sha>` to select a different commit on `dev` that has yet to reach
`main`. To replace an open release, use `--supersede`. The script opens the new
PR before closing the previous one with a link. Cuts on the same UTC date use
`release/YYYY-MM-DD`, then `-2`, `-3` and so on. Land any release fixes on
`dev` and cut a new snapshot so the release head stays on `dev`'s history.

Pushing a semver tag to `main` triggers the tagged release workflow.

```bash
git tag v0.2.0
git push origin v0.2.0
```

The release workflow:
1. Runs the full CI suite as a gate
2. Builds and pushes Docker images to GitHub Container Registry (`ghcr.io`)
3. Creates a GitHub Release with an auto-generated changelog

Only maintainers should create release tags. Contributors do not need to worry about releases -- just open PRs against `dev`.

---

## Resources

| Document | Description |
|----------|-------------|
| [README.md](README.md) | Project overview, quick start, features |
| [docs/API.md](docs/API.md) | Full API reference with request/response schemas |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | System architecture, data flows, database schema |
| [docs/DEVELOPER_GUIDE.md](docs/DEVELOPER_GUIDE.md) | In-depth development patterns and conventions |
| [docs/SECURITY.md](docs/SECURITY.md) | Security architecture and threat model |
| [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) | Production deployment guide |
| [docs/ENCRYPTION_ARCHITECTURE.md](docs/ENCRYPTION_ARCHITECTURE.md) | Envelope encryption and KMS integration |
| [docs/NODE_PROXY.md](docs/NODE_PROXY.md) | Credential node setup and usage |
| [docs/NYXID_NODE.md](docs/NYXID_NODE.md) | Node agent CLI reference |

---

## License

By contributing to NyxID, you agree that your contributions will be licensed under the [MIT License](LICENSE).
