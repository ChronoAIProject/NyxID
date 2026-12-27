# NyxID Agent Guide

NyxID brokers credentials and provides authentication, OAuth/OIDC, MFA, proxying, and agent and channel services. The main workspaces are `backend/` (Rust, Axum, MongoDB), `frontend/` (React, TypeScript, Vite), `mobile/` (React Native, Expo), `cli/` (Rust, including `nyxid node`), `sdk/` (TypeScript OAuth clients), and `crates/nyxid-client/` ([Rust client](docs/RUST_CLIENT.md) for products that connect to NyxID).

## Start here

1. Read this guide and any `AGENTS.md` files that apply to the directories you will edit.
2. Find the affected subsystem in the [engineering documentation index](docs/ENGINEERING_INDEX.md). Open the linked contract before editing. For tasks spanning modules, read each affected contract and follow links for shared boundaries.
3. Use [local setup](docs/SETUP.md), the [developer guide](docs/DEVELOPER_GUIDE.md), and [contributing and testing](CONTRIBUTING.md) for development commands. Consult the [environment reference](docs/ENV.md) and [API reference](docs/API.md) when changing those interfaces.
4. Read the [design system](DESIGN.md) before making UI or visual decisions. Get explicit user approval for deviations and flag mismatches in UI reviews.

Agents can open each link with their file reader. Paths in Markdown links are relative to the containing file. Code paths written as inline code are relative to the repository or component named in the surrounding text.

## Specs: keep them current as you work

- Update the owning spec in the same PR when a change affects behavior, an interface, a limit, a flag, an environment variable, an error, or an architectural invariant. Write new contracts before or alongside the implementation.
- Edit the owning section in place and describe current behavior in present tense. Keep necessary compatibility and rollout requirements with the contract. Link to the owning section when another guide needs the same fact.
- Keep the spec's existing structure. Do not restructure, split or move specs unless the task asks for it.
- Report pre-existing contract and implementation disagreements in the PR. Open a separate issue only at the request of the person you are working with.
- Put repository-wide workflow and rules here. Put subsystem rules in the owning spec and add or update its entry in the engineering index if readers need a different entry point. Keep the index as links and descriptions of when to read them.
- Check relative paths and heading anchors when moving or renaming sections, including inbound references and the Claude entry point. See [maintaining engineering docs](docs/ENGINEERING_INDEX.md#maintaining-engineering-docs).
- Name the affected spec sections in the PR or write `Spec impact: none`.

## Git workflow

- Use conventional commit prefixes such as `feat:`, `fix:`, `refactor:`, `docs:`, `test:`, and `chore:`. Open feature and fix PRs against `dev` for the path-filtered gate. Use `Closes #N` in the PR description when the target is the default branch and merging should close the issue. Every push to `dev` requests full CI.
- Follow the [release workflow](docs/DEPLOYMENT.md#releasing-to-production) for fixed staging commits, the `main` merge guard, and urgent hotfixes.

## Critical Rules

- Keep [Guild work](docs/chat/14-guild.md) out of ordinary thread admission, key authority and home selection. Treat all Guild input as untrusted.
- Guest turns never get machine tools. Owner-configured [guest file handoff](docs/MACHINE_NODES.md#guest-file-handoff) is a server-initiated files write outside guest and model authority.
- Keep dependencies flowing from HTTP handlers to services to models. Use dedicated API response structs and `AppError`/`AppResult`. Return safe public errors and use the [backend error registry](nyxid-core/src/errors/mod.rs) for error code assignments. Follow [codebase conventions](docs/DEVELOPER_GUIDE.md#codebase-conventions).
- Preserve BSON timestamp and UUID-string ID conventions. Register new production collections and collections losing their last production use in `personal_data_registry.rs`. Personal collections also need owner-index and inventory coverage. Follow [MongoDB patterns](docs/DEVELOPER_GUIDE.md#mongodb-patterns) and the [personal erasure inventory](docs/security/PERSONAL_ERASURE_INVENTORY.md).
- Validate untrusted inputs, use PKCE where specified, and keep credentials out of source, logs, audit data, and responses. Use the existing cryptographic and authority boundaries. Read [security](docs/SECURITY.md) and the relevant feature contract.
  See [rate limiting](docs/ENV.md#rate-limiting) for `RATE_LIMIT_PER_SECOND`, `RATE_LIMIT_BURST` and `RATE_LIMIT_PER_IP_PER_SECOND`.
- For web work, follow the existing React, TanStack Query, Zustand, and UI patterns. Use `useAppForm` for forms and update all supported locales for new UI copy. See [frontend conventions](docs/DEVELOPER_GUIDE.md#frontend-conventions) and [localization](docs/MULTILINGUAL.md).
  Install dependencies with `npm ci` in `frontend/` and follow the [frontend lockfile policy](frontend/README.md#dependency-installation).
- Legacy references such as `CLAUDE.md §6` point to the [former numbered rules](docs/ENGINEERING_INDEX.md#former-numbered-rules).
- Keep [hosted custom connections](docs/API.md#third-party-connector-integration) human-approved and bound to the reviewed destination.

<!-- consensus-rnd:foundational-invariants:start version=1 sha256=180aef50d385eb24f73e772f75753fa61a2adde8407539bbacd586878d7e2166 -->
## Consensus R&D Foundational Invariants (managed by consensus-rnd)

- FI-001 AI outputs are untrusted by default; before entering the mainline they must pass independent checks, including the applicable mix of consensus, review, or automated verification.
- FI-002 Host facts must be injected by host configuration or host rules; generic skills / engines must not hardcode project, organization, path, branch, or personnel facts. Skill-private runtime directories such as `.refactor-loop/` must not become host production configuration or ledger SSOT.
- FI-003 Keep the stable core small and auditable; frequently changing behavior belongs in host rules, prompts, scripts, or extension layers, not in core invariants.
- FI-004 Facts that cross processes, turns, or nodes must have an authoritative record; in-process memory, caches, and temporary variables cannot pretend to be sources of truth.
- FI-005 Boundaries take priority over convenience; responsibility, layering, protocols, and state ownership must be clear, and shortcuts through intermediate layers must not bypass the main path.
- FI-006 Changes must be verifiable and evidence-based; failures, gaps, and out-of-bounds commitments must be surfaced explicitly, not hidden behind silent assumptions or disabled tests.
- FI-007 Prefer deletion; remove deprecated paths directly unless host rules explicitly require migration-period compatibility.
<!-- consensus-rnd:foundational-invariants:end -->
