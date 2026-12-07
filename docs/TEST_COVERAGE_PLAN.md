# Test Coverage Plan — CLI + FE Wizard (W21)

Plan for the W21 test-coverage epic: GitHub issues **#782, #783, #784** (CLI commands),
**#787** (FE CLI wizard), and **#785** (CI coverage gates). FE web flows (#786) and the
BE hot-path (#788) are tracked separately.

Languages: CLI = **Rust** (`cargo nextest`), FE wizard = **TypeScript/React** (`vitest` +
`@testing-library/react`). Note: the `react-native-testing` skill does **not** apply to the
web wizard (#787 is React web, not React Native); the relevant new skill is `rust-testing`.

## Guiding principles ("best practice + within designed limits")

- **No production behavior changes.** Tests use seams the code already exposes.
- **CLI seam:** commands build their client via `ApiClient::from_auth(&auth)`, and
  `AuthArgs.base_url` (public) + `access_token` (public, overrides saved token) let a test
  point any command at a mock server with zero refactor. `ApiClient::new(base_url, token)`
  is also public for lower-level tests.
- **No trait abstraction over `ApiClient`.** We mock at the HTTP boundary (`wiremock`),
  which matches the existing architecture, instead of wrapping the client in a trait +
  `mockall` (that would be an architectural change, outside designed limits).
- **Applying the `rust-testing` skill:** integration-at-the-boundary over heavy mocking;
  `#[cfg(test)]` modules; `rstest`/`proptest` where parameterized/property tests help;
  no `sleep()` in tests (inject time); `cargo-llvm-cov` for the gate.
- **FE:** extend the existing idiom in `auth-flows.test.tsx` — pure business logic
  extracted into dependency-injected functions (see `auth-flow-polling.ts`), components
  mocked via `vi.mock("@/lib/api-client")`. No new test infra, no component behavior changes.
- The **only** code change permitted is extracting a small *behavior-preserving* pure
  helper when logic is otherwise unreachable (the move `service.rs` already made).

## Tooling

- **Added:** `wiremock = "0.6"` to `cli/Cargo.toml` `[dev-dependencies]` (test-only; vetted —
  LukeMathWalker, 52M downloads, MIT/Apache, mainstream deps already in the graph).
- **Shared helper:** `cli/src/test_support.rs` → `mock_auth(uri)` / `mock_auth_with_output(uri, fmt)`
  build an `AuthArgs` pointed at a `MockServer` with a token override (no `$HOME`/token-file
  dance needed, because `resolve_access_token` returns the explicit token first).
- Tests are **inline `#[cfg(test)] mod tests`** per command file (binary crate has no `lib.rs`,
  so external `tests/` can't reach crate internals).

### Reusable CLI pattern

```rust
let server = MockServer::start().await;
Mock::given(method("POST")).and(path("/api/v1/...")).and(body_json(json!({...})))
    .respond_with(ResponseTemplate::new(200).set_body_json(json!({...})))
    .expect(1).mount(&server).await;
run(SomeCommand::Variant { /* fields */, auth: mock_auth(server.uri()) })
    .await
    .expect("ok");
// MockServer verifies `.expect(1)` on drop.
```

For commands with a wizard gate (`api-key create`/`rotate`), pass `terminal: true` to force
the scripted/headless path (byte-identical to pre-wizard CI behavior).

## Status (live tasks tracked in the harness task list)

| # | Task | Ticket | Status |
|---|------|--------|--------|
| 1 | Add & verify `wiremock` dev-dependency | infra | ✅ done |
| 2 | Shared CLI test helper (`mock_auth`) | infra | ✅ done |
| 3 | `endpoint.rs` command tests (reference) | #784 | ✅ done (5 tests) |
| 4 | `external_key.rs` + `catalog.rs` tests | #784 | ✅ done (11 tests) |
| 5 | `api_key.rs` command + binding tests | #784 | ✅ done (12 tests) |
| 6 | `service.rs` command-level tests | #784 | ⏳ next |
| 7 | `auth_flows.rs` + `mfa.rs` tests | #783 | pending |
| 8 | `oauth.rs` + `pairing.rs` tests | #783 | pending |
| 9 | `proxy.rs` + `mcp.rs` tests | #782 | pending |
| 10 | `approval.rs` + `notification.rs` tests | #782 | pending |
| 11 | `channel_bot.rs` + `channel_event.rs` tests | #782 | pending |
| 12 | FE wizard pure-function tests | #787 | pending |
| 13 | FE wizard component tests | #787 | pending |
| 14 | FE cli-pair pages + cli-auth page | #787 | pending |
| 15 | CI coverage gates | #785 | pending (last) |

**28 tests passing so far, zero production-code changes.**

## Per-ticket test cases

### #784 — key & service management (CLI)
- `endpoint`: list (json/table/empty), update body shape, delete (`--yes`), 5xx surfaces as error.
- `external_key`: list, rotate (credential body), empty-credential rejection, delete.
- `catalog`: list (default + `--all` query param), show `<slug>`, endpoints `<slug>`; pure
  `truncate_line`.
- `api_key`: create (+`--platform`, scripted via `terminal:true`), list, show, rotate, delete,
  update (only-changed-fields body), `bind` (3-request auto-resolve flow); ambiguous-name
  refusal in `find_key_by_name`; pure `array_from_response`.
- `service` (next): `add` (HTTP + SSH + `--org` ownership), list, show, update, delete —
  extend the existing 44 pure-helper tests with command-level I/O paths.

### #783 — auth & onboarding (CLI)
- `login` happy + bad-creds; MFA challenge TOTP success/failure/rate-limit.
- `mfa setup/confirm/disable`.
- `oauth` device-code: pending → approved → token saved (uses `HomeGuard` + `save_tokens`).
- `pairing` reserve → claim → consume + expired-code.

### #782 — runtime & integration (CLI)
- `proxy` HTTP (extend existing `proxy_request` tests in `api.rs`) + WS path.
- `mcp` session lifecycle.
- `approval` request → approve/deny/expire.
- `notification` register/list/remove device token.
- `channel-bot register` (telegram/lark/discord) + `update` (verification-token/encrypt-key).
- `channel-event` ingress + dedup.

### #787 — FE CLI wizard
- Pure units: `reserve-action.ts` (success/expired/already-consumed), `client.ts` (network
  failure/token expiry/terminal status), following the `auth-flow-polling.ts` DI idiom.
- Components (extend `auth-flows.test.tsx` pattern): `shell`, `step-label`, `wizard-footer`,
  `catalog-grid` (filter→select→propagate), `name-input`, `scope-picker` +
  `access-scope-card`, `confirm-panels` (submit happy + validation error),
  `disconnect-banner`, `display-once-panel`, and `upstream-error-banner` (new — folded into
  scope; predates the ticket's file list).
- Pages: `cli-pair/index.tsx`, `cli-pair/display-once.tsx` (shows secret once, blocks
  re-display), `pages/cli-auth.tsx` (helpers test already exists).

### #785 — CI coverage gates (do last)
- `cargo llvm-cov` for `nyxid` + `nyxid-cli`; `vitest run --coverage` (install
  `@vitest/coverage-v8`, add `test:coverage` script + `vite.config.ts` coverage block).
- PR comment with per-component line-% delta; initial thresholds (BE ≥40 / CLI ≥30 / FE ≥15)
  with a ratchet plan.

## Sequencing
Setup (1–2) → #784 (3–6) → #783 (7–8) → #782 (9–11) → #787 (12–14) → #785 gates (15).

## Frontend coverage ratchet and browser integration

The measured reference is the latest successful dev CI run on 2026-12-04,
[run 47268964639](https://github.com/ChronoAIProject/NyxID/actions/runs/47268964639/job/144924222852),
commit `8d9eead0f5faf4b02279d19f2244a97583944b50`. The
`coverage-frontend` artifact contains the machine-readable summary and LCOV.

| Metric | Covered / total | Measured |
| --- | ---: | ---: |
| Lines | 47,362 / 59,213 | 79.98% |
| Branches | 52,184 / 69,909 | 74.64% |
| Functions | 15,207 / 20,186 | 75.33% |
| Statements | 51,775 / 66,003 | 78.44% |

Vitest, the CI head summary and the CI head gate share
`frontend/coverage-thresholds.json`. Line coverage must reach 75%.
The head job runs on frontend and CI changes, including PRs into dev.
It publishes the summary and LCOV even when the gate fails. Base comparisons
are informational.

### Priority gaps and next ratchets

Counts below come from the per-file summary of that same CI artifact.
Prioritize behavior with significant user impact.

| Area | Uncovered lines | Uncovered branches | Priority scenarios |
| --- | ---: | ---: | --- |
| Assistant components | 2,442 | 3,883 | Chat lifecycle, editor and machine panel state transitions |
| Pages | 2,482 | 3,518 | Service detail, channel settings and administrative workflows |
| Dashboard components | 1,613 | 1,952 | Connection form, credential selection and service deletion |
| Assistant libraries | 899 | 1,707 | Stream cancellation, reconnect and terminal-state recovery |
| Hooks | 1,014 | 953 | Query errors, lifecycle changes and invalidation |
| Auth components | 113 | 305 | Login resume, password/MFA state and session restoration |

Specific branch gaps include `return-url.ts` (18/33), the
`add-key-dialog.tsx` connection form (644/981), `auth-flows.tsx` CLI wizard
(131/276), and `channel-bot-detail.tsx` (214/453).

1. Enforce 75% lines from the measured 79.98% baseline, cover ordinary OAuth
   session-resume decisions and gate a real-backend core browser journey.
2. Extend focused auth, connection and page tests to exercise missing branches
   and error states. After at least three consecutive successful full dev
   measurements at or above 80% lines, raise the line gate to 78%.
3. Extend assistant lifecycle and hook error/recovery tests and review the
   branch/function totals alongside lines. Raise the line gate to 80% after
   three consecutive successful full dev measurements at or above 82%.
   Establish a branch gate after measuring a stable branch baseline.

Each ratchet records its actual dev CI artifact, commit, counts and gate.
Thresholds only increase, and changes in coverage exclusions require review.

### Playwright configuration inventory

Run `npm run test:e2e -- --config <file>` from `frontend/`, with the
fixture prerequisites below. The default command is `npm run test:e2e`.
Shared Chromium settings and strict fixture Vite startup live in
`playwright.shared.ts`. Specialized configurations retain their test
matchers, worker counts, ports, launch options and diagnostics.

| Configuration | Purpose / environment | CI selection |
| --- | --- | --- |
| `playwright.config.ts` | Broad HTTP fixture suite, Vite fixture server | Manual |
| `playwright.connection-availability.config.ts` | Composer availability fixture, strict Vite port 4635 | Manual |
| `playwright.feature-flags.config.ts` | Admin flags with browser-intercepted APIs, port 4861 | Manual |
| `playwright.machine-detail.config.ts` | Machine detail, browser-intercepted APIs and dead backend proxy, port 4628 | Manual |
| `playwright.remote-machine.config.ts` | Remote machine fixtures, dead backend proxy, port 4627 | Manual |
| `playwright.platform-personal.config.ts` | Personal platform HTTP fixtures, development Vite | Manual |
| `playwright.platform-setups.config.ts` | Platform setups HTTP fixtures, no backend forwarding, port 4634 | Manual |
| `playwright.pricing-alignment.config.ts` | Pricing fixture server, port 4687 | Manual |
| `playwright.skillsets.config.ts` | Fixture suite on separate port 4793, filter by spec path for skillsets | Manual |
| `playwright.browser-sso.config.ts` | Disposable TLS multi-host SSO stack via `node frontend/scripts/browser-sso-fixture.mjs` from repo root | Manual, see [Browser SSO](BROWSER_SSO_OPERATIONS.md) |
| `playwright.production.config.ts` | Local production-build/nginx harness with transport fixtures | Manual, see [Browser Security Policy](BROWSER_SECURITY_POLICY.md) |
| `public-playwright.config.ts` | Local built public site at `PUBLIC_TEST_ORIGIN` (default port 4188) | Manual |
| `e2e-local/playwright.config.ts` | Issue-specific real local stacks and the disposable core browser journey | Core journey in `Frontend Core Backend E2E`; other specs manual |

The frontend CI lanes also execute the production Rive worker browser check
directly. It is independent of the 13 Playwright configurations.

### Disposable core backend journey

From the repository root, with a local Docker daemon, Rust toolchain, Node
and OpenSSL installed:

```sh
cargo build --locked -p nyxid --bin nyxid-server
npm --prefix frontend ci
npm --prefix frontend exec -- playwright install chromium
python3 frontend/scripts/run-core-backend-e2e.py
```

On CI the Chromium installation uses `--with-deps`. The dedicated job runs
on frontend, backend or CI changes and full release gates. It contributes to
`CI Pipeline`. No external service or genuine account is required.

The runner uses a fresh, uniquely named MongoDB 8 single-node replica set,
loopback-only MongoDB port, new RSA keys and random encryption/bootstrap
credentials in a temporary directory. It starts the real backend executable
from the checkout and Vite with dedicated ports and an explicit proxy target.
The backend environment is allowlisted. Frontend environment files are refused
so a developer's hosted preview configuration cannot enter the journey.
The backend child inherits an explicit `RUST_MIN_STACK` value when supplied,
otherwise it uses the existing `8388608` CI default used by backend tests and
the browser SSO fixture.
The only configured service is the runner's synthetic local HTTP endpoint.
The browser admits only its exact local application origin and serves an empty
external font stylesheet locally.

The test provisions a synthetic administrator and a regular person using the
real backend APIs. It exercises browser password login, onboarding, custom
service credential creation, persisted readback after reload, connection
deletion and logout. Browser transport requests go to the real API via Vite.
Each invocation creates fresh data and uses one worker with zero retries.
The runner stops its own child processes, removes its MongoDB container and
tmpfs data, and deletes its temporary keys on exit, including assertion failures
and interrupts. Run it again to get an independent database.

Diagnostics are grouped by run ID under
`frontend/test-results/core-backend/` (backend, Vite, MongoDB logs and failed
Playwright traces/screenshots). CI uploads that directory on failure for
seven days. These artifacts contain only synthetic test account data. Investigate
startup, replica-set primary election, readiness, and then the named browser
step. Individual legacy local specs need their own issue-specific setup.
