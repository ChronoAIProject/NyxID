---
title: Other commands
description: Reference for the remaining nyxid commands — updating the CLI, hosted connect links, account & MFA, sessions, approvals, notifications, endpoints, credentials, service accounts, developer apps, channel relay, admin, and telemetry.
---

The pages above cover the headline command groups. This is the catch-all reference for everything else `nyxid` exposes: keeping the CLI itself current, hosted connect links, account and session management, approvals and notifications, endpoints and credentials, service accounts and developer apps, channel relay, admin, and telemetry. Run `nyxid --help` or `nyxid <command> --help` for the authoritative flag list.

:::note
Commands that call the NyxID API accept the common flags `--base-url`, `--access-token` / `--access-token-env`, `--profile`, and `--output table|json`. Account-bootstrap commands (`login`, `register`, password reset) take `--base-url` explicitly. See [Authenticate](/docs/cli/getting-started/authenticate).
:::

:::tip
Secret-issuing commands (`api-key create`, `service-account create`, `node register-token`, `*-rotate`, …) open a browser wizard so the new secret is shown in a page you control. Add `--terminal` to print it to the terminal instead, or `--no-wait` to create a remote pairing and pick the result up later with [`nyxid pairing resume`](#pairing).
:::

## connect

Create a single-use hosted link for a catalog service. The human reviews the request and completes OAuth, device-code authorization, or API-key entry in the browser.

```bash
nyxid connect github --scope public_repo
nyxid connect github --scope "public_repo,read:org" --scope user:email
nyxid connect github --scope public_repo --no-wait --output json
```

`--scope SCOPES` is repeatable and accepts comma- or space-separated values. Hosted connect links carry these scopes on top of provider defaults and display them for consent. Non-empty scopes are rejected for API-key/no-auth services, providers that disable OAuth scopes, and OpenAI-format device-code providers. Omit the flag for default permissions. CLI versions older than **0.18.1** have no `connect --scope`; update the CLI first.

`--label` names the request, `--no-wait` returns the link immediately, and `--timeout` sets the wait limit (default 900 seconds). JSON output includes non-empty `scopes`. Agents can also use MCP `nyx__connect_service` with `scopes: ["public_repo"]`, then `nyx__wait_for_connection`.

To add scopes to an **existing connection**, use the console: **External Services → connection → Manage permissions**.

For bot setup with signed completion notifications, use [channel-bot connect-link](#channel-bot-connect-link).

## update

Keep the CLI and your installed AI skills current. With no flags, `nyxid update` upgrades the `nyxid` binary to the latest GitHub release, verifies the release attestation, then hands off to the freshly-installed binary to refresh installed skills.

```bash
nyxid update                     # update the CLI binary, then skills
nyxid update --check             # print installed vs. latest, install nothing
nyxid update --check --json      # include install source and recommended upgrade command
nyxid update --list-versions --output json  # machine-readable installed versions
nyxid update --force             # deliberately replace/migrate a managed installation
nyxid update --rollback --force  # explicitly override managed-install rollback protection
nyxid update --version 0.4.0     # pin a specific release
nyxid update --skills-only       # refresh AI skills only, skip the binary
nyxid update --rollback          # point nyxid back at the previously retained version
nyxid update --list-versions     # list installed prebuilt versions
nyxid update --from-source --version X.Y.Z  # build that release at its resolved commit
```

- `--force` overrides package-manager self-update protection for binary updates and rollback. It conflicts with `--check`, `--list-versions`, and `--skills-only`. See [managed-install behavior](/docs/cli/getting-started/install#update) for package-manager commands and environment overrides.
- `--json` and `--output json` select structured release checks, version listings, and managed-install refusals. These flags belong to `update`; `update auto status --json` uses its own flag.
- The updater retains the **3** most recent prebuilt versions so `--rollback` can revert a bad upgrade instantly.
- `--from-source` explicitly resolves the selected release to an immutable commit, builds with `cargo install --rev <commit> --locked`, checks the compiled version, and activates a marked local source build. It holds automatic upgrades until an attested prebuilt release is installed and the hold is resumed. Missing releases/assets never select default-branch source automatically.
- On Linux arm64 source builds, the updater uses `CC=clang` when `clang` is available and otherwise reports the `CC=clang` workaround if it detects the `aws-lc-sys` `gcc#95189` compiler guard.
- Attestation verification is mandatory. `--insecure-skip-verify` has been removed; manual and unattended prebuilt updates fail closed.
- `--base-url` selects the NyxID instance to fetch skill content from (defaults to your saved login URL).

## ai-setup

Install and maintain the persistent NyxID skill files that teach a coding assistant to broker credentials through the CLI. See [Set up Claude Code, Cursor & Codex](/docs/ai/guides/claude-code-cursor-codex).

```bash
nyxid ai-setup install --tool claude-code   # claude-code | cursor | codex | openclaw | generic
nyxid ai-setup update [--tool <tool>]        # update all installed skills, or just one
nyxid ai-setup status                        # show which tools have skills installed
```

## Account & sign-in

Bootstrap and tear down the locally stored session. Day-to-day login lives in [Authenticate](/docs/cli/getting-started/authenticate).

```bash
nyxid login --base-url <BASE_URL>        # selectable device-code v2 approval (desktop default)
nyxid login --callback --base-url <BASE_URL> # local browser callback; full account session without code entry/review
nyxid login -c --base-url <BASE_URL>     # --clipboard: copy the user code before browser opening
nyxid login --device --base-url <BASE_URL>  # force RFC 8628 device-code flow (no local browser needed)
nyxid login --agent-key --profile agent --base-url <BASE_URL> # choose/create an Agent Key in the web UI or approve by phone QR
nyxid login --password --email <addr>    # email + password (only if EMAIL_AUTH_ENABLED)
nyxid logout                             # clear the stored session
nyxid register --base-url <URL> --email <addr> --invite-code <CODE>
nyxid verify-email --token <TOKEN>       # confirm a new account
nyxid forgot-password --email <addr>     # request a reset email
nyxid reset-password --token <TOKEN>     # set a new password (use --password-env)
nyxid whoami                             # current identity
nyxid status                             # session + instance summary
nyxid doctor [--json]                    # local connectivity / config diagnostics
```

`login --agent-key` authorizes only an Agent Key credential, with no account session or fallback. It conflicts with `--password`, `--device`, `--callback`, and `--code`; `--profile` and `--base-url` select its storage and backend. `whoami` and `status` report Agent Key identity, and `logout` revokes the calling login credential before clearing it locally. See [Agent Key login](/docs/cli/getting-started/authenticate#agent-key-login).

`--clipboard` is best-effort and copies only the user code. It conflicts with `--password` and `--code`, and is allowed with `--callback` for its device-code fallback. `--output json` and `--no-wait` print the code without copying or opening a browser. `--callback` falls back to device-code login if the browser cannot open; it conflicts with `--password`, `--device`, `--agent-key`, `--code`, and `--no-wait`, and explicitly rejects `--output json` and `login resume`.

## profile

Manage your user profile and OAuth consents.

```bash
nyxid profile update --name "New Name"
nyxid profile delete [--yes]             # delete your account
nyxid profile consents                   # list apps you've granted access
nyxid profile revoke-consent <client_id> [--yes]
```

## mfa

Manage time-based one-time-password (TOTP) multi-factor auth.

```bash
nyxid mfa setup            # browser wizard: QR code, verification, recovery codes
nyxid mfa setup --terminal # scripted path: prints secret + provisioning URL
nyxid mfa verify --code <CODE>
nyxid mfa status
```

Use an account session to read MFA status. Agent Key identity does not include
account MFA settings, so `nyxid mfa status` exits with an error for an Agent Key.

## session

```bash
nyxid session status       # current account session: rolling and absolute deadlines
nyxid session list         # active sessions, with expiry warnings
nyxid session status --output json
nyxid session list --output json
nyxid session refresh      # rotate tokens; cannot extend the absolute session cap
```

Account sessions have a fixed 30-day cap even with active use. Refresh tokens
roll for seven days by default, within that cap. Both status and list expose
`refresh_expires_at`, `session_expires_at` and `expiry_warning`; unknown metadata
is null. Text and JSON warn within three days of the absolute deadline. See
[Account-session lifetime](/docs/cli/getting-started/authenticate#account-session-lifetime-and-unattended-work)
for refusal codes and the `login --agent-key` unattended path.

## notification

Set your global approval preference and the account-wide notification switches.

```bash
nyxid notification settings
nyxid notification update --approval-mode writes_only   # or: all, off
nyxid notification update --approval-push false --approval-telegram true
nyxid notification telegram-link        # link a Telegram account
nyxid notification telegram-disconnect
```

Each `update` flag writes one account setting:

| Flag | Settings field | Effect |
|---|---|---|
| `--approval-mode <mode>` | `global_approval_mode` | Global approval preference: `off` (the default), `writes_only` (approval for writes and destructive operations only) or `all`. |
| `--approval-push <bool>` | `push_enabled` | Account-wide push switch. `false` stops every push to your devices, not only approvals (NyxBot Notifications included). `true` requires a registered device. |
| `--approval-telegram <bool>` | `telegram_enabled` | Account-wide switch for the NyxID Telegram bot's notices, not only approvals. `true` requires a linked Telegram account. |
| `--approval-email <bool>` | `approval_required` | Legacy global approval toggle, kept for compatibility: `true` selects **All requests**, `false` selects **Off**. It does not send email; NyxID has no email notification channel. Cannot be combined with `--approval-mode`. |

## approval

Review and decide credential-use approvals, manage standing grants, and set per-service policy. For the model see [Approvals](/docs/shared/concepts/approvals). Add `--org <id|slug|name>` to act on an organization you administer.

```bash
nyxid approval list                      # pending + recent requests
nyxid approval show <id>
nyxid approval approve <id>
nyxid approval deny <id> [--reason <text>]
nyxid approval grants                    # standing time-based grants
nyxid approval revoke-grant <id> [--yes]
nyxid approval enable                    # global preference: All requests
nyxid approval disable [--yes]           # global preference: Off
nyxid approval service-configs           # per-service policy list
nyxid approval set-config <id> --require-approval true --approval-mode grant
```

`approve` sends `{"approved": true}` and `deny` sends `{"approved": false}` to `POST /api/v1/approvals/requests/{id}/decide`. A successful denial returns `status: "rejected"` and the command exits 0. With `--output json`, stdout contains the decision response. The optional `--reason` adds a `reason` field to the request that the server does not store.

If approving or denying returns HTTP 422 about a missing `approved` field, check `nyxid --version`. Versions 0.71.0 and 0.78.0 send incompatible `decision` strings. Build a checkout containing #2885 with `cargo build --locked -p nyxid-cli` and use its `./target/debug/nyxid`, or install a published release once it includes the repair. While v0.78.0 is the latest release, `nyxid update` does not provide the repair. Changing `--reason` or `--output` does not correct the request body.

`set-config` takes a `UserService` ID (from [`nyxid service list`](/docs/cli/reference/service)) or a catalog ID; `--approval-mode` is `per_request` (every call) or `grant` (approval mints a reusable grant).

### Organization service approvers

Sign in as an Admin entitled to the service. Pass an organization UUID, slug or exact display name and an owned connection or catalog service ID.

```bash
nyxid approval approvers show --org acme --service "$SERVICE" --output json
nyxid approval approvers set --org acme --service "$SERVICE" --set "$ALEX,$SAM"
nyxid approval approvers set --org acme --service "$SERVICE" --remove "$SAM" --add "$RAVI"
nyxid approval approvers set --org acme --service "$SERVICE" --inherit
```

`show` lists eligible person UUIDs, their display names and whether editing is available. `--inherit` includes future eligible Admins automatically. `--set` replaces the list. With `--add` or `--remove`, the CLI starts from the saved list, or from the current eligible candidates when inheriting. A change to that inherited set saves a named snapshot. An ineffective edit preserves inheritance. Named lists must contain 1–128 distinct eligible Admins.

Each edit reads the config UUID and revision before submitting. If another Admin edits or replaces the config in between, the command reports 409. Run `show` and review the current policy before submitting a new edit. Both commands accept `--output json`. The JSON field `approver_user_ids` is null for inheritance and an empty array if automatic pruning removed every named approver.

## endpoint

Manage the raw target URLs (`UserEndpoint`) behind your services. See [Endpoints, keys & services](/docs/shared/concepts/endpoints-keys-services).

```bash
nyxid endpoint list
nyxid endpoint update <id> --url <new-url>
nyxid endpoint delete <id> [--yes]
```

## external-key

Manage the external credentials (`UserApiKey`) your services inject — API keys, bearer tokens, OAuth tokens.

```bash
nyxid external-key list
nyxid external-key rotate <id> --credential-env <ENV_VAR>
nyxid external-key delete <id> [--yes]
```

## provider

```bash
nyxid provider disconnect <provider_id> [--org <id|slug|name>]
```

Disconnect a connected provider token. `--org` targets an org-owned token (admin required).

## oauth bindings

Inspect and revoke broker bindings — server-side credential handles issued for delegated access. See [OAuth & OIDC identity](/docs/shared/concepts/oauth-oidc).

```bash
nyxid oauth bindings list
nyxid oauth bindings show <hash>         # full SHA-256 hex, or an 8+ char prefix
nyxid oauth bindings revoke <hash> [--yes]
```

## service-account

Machine-to-machine identities for the OAuth2 `client_credentials` grant. The `client_secret` is shown once at create / rotate.

```bash
nyxid service-account create --name <name> --scopes "llm:proxy roles" [--org <id|slug|name>]
nyxid service-account list [--org <id|slug|name>] [--search <q>]
nyxid service-account show <id>
nyxid service-account update <id> [--name|--scopes|--is-active <bool>]
nyxid service-account delete <id> [--yes]
nyxid service-account rotate-secret <id>     # revokes existing tokens
nyxid service-account revoke-tokens <id>     # revoke all active tokens, keep the SA
```

## developer-app

Register OIDC clients so downstream apps can "Sign in with NyxID." See [Register a developer app](/docs/web/guides/developer-apps).

```bash
nyxid developer-app create --name <name> --redirect-uri <uri> [--client-type public|confidential]
nyxid developer-app list [--org <id|slug|name>]
nyxid developer-app show <id>
nyxid developer-app update <id> [--name|--redirect-uri|--allowed-scopes|--delegation-scopes]
nyxid developer-app delete <id> [--yes]
nyxid developer-app rotate-secret <id>       # confidential clients only
```

## node-credential

Push credential-setup metadata to a [credential node](/docs/cli/reference/node) operator, who then accepts it locally with `nyxid node credentials accept`. See [Set up a credential node](/docs/cli/guides/credential-node).

```bash
nyxid node-credential push <node> --slug <service> \
  --injection-method header|query-param|path-prefix \
  --field-name <name> [--target-url <url>] [--label <text>]
nyxid node-credential list <node>            # pending pushes
nyxid node-credential cancel <node> <pending_id> [--yes]
```

## channel-bot

Bridge a messaging platform (Telegram, Discord, Lark/Feishu, Slack) to an agent API key. See [Connect a channel bot](/docs/cli/guides/channel-bots).

```bash
nyxid channel-bot register --platform telegram --label support --token-env <ENV>
nyxid channel-bot update <id> --verification-token <tok> [--encrypt-key <key>]
nyxid channel-bot list [--org <id|slug|name>]
nyxid channel-bot show <id>
nyxid channel-bot delete <id> [--yes]
nyxid channel-bot verify <id>                # re-check token + re-register webhook
nyxid channel-bot health <id>                # delivery diagnostics + recommended action
```

### channel-bot connect-link

Create a tracked bot setup request and return immediately without polling:

```bash
nyxid channel-bot connect-link discord --label "Support bot" \
  --webhook-url https://app.example.com/events/nyxid \
  --webhook-signing-secret-file ./nyxid-webhook.key \
  --callback-url https://app.example.com/setup/return \
  --expires-in 900 --output json
nyxid channel-bot connect-link-status <request-id> --output json
nyxid channel-bot cancel-connect-link <request-id> --output json
```

`--org <id|slug|name>` selects an organization you administer. `--requested-by`
sets an app display name; authenticated agent-key and OAuth app names take
precedence. Direct webhooks require `--webhook-signing-secret-file` to save the
one-time signing secret for your receiver.
The webhook receives signed `channel_connect.completed`, `.cancelled`, or
`.expired` events. The optional browser callback runs after explicit user
continuation. `connect-link-status` is available for diagnostics and recovery;
it returns no tokens or secrets. Existing `nyxid connect` service commands and
`channel-bot register --managed` retain their current behavior.

The CLI creates the secret file with mode `0600` on Unix and refuses existing files or symlinks before creating the request. JSON and terminal output contain the file path and signing key ID, never the signing secret. JSON uses `webhook_signing_secret_file` for the path. Configure your receiver with the file's contents. The HTTP API still returns the signing secret once to the creating platform. This command does not use the browser secret-delivery wizard or require `--no-wait`. See [Receive a completion callback](/docs/web/guides/channel-bots#receive-a-completion-callback) for signature verification and [connect](#connect) for service connection links.

### channel-bot route

Map platform conversations to the agent that should answer them.

```bash
nyxid channel-bot route create --bot-id <id> --agent-key-id <id> [--conversation-id <id>] [--default-agent]
nyxid channel-bot route list [--bot-id <id>]
nyxid channel-bot route update <id> [--agent-key-id|--default-agent|--active <bool>]
nyxid channel-bot route delete <id> [--yes]
```

## channel-event

Push device / analyzer events through the HTTP Event Gateway to an agent. Requires an agent API key (`nyxid_ag_…`) bound to the target conversation — session tokens are rejected.

```bash
nyxid channel-event push --conversation-id <id> --source <name> --type <event> \
  [--payload-json '{...}' | --payload-file <path>] --api-key-env <ENV>
```

### channel-event channel

Device channels are conversation rows with no backing bot — somewhere for the gateway to address events.

```bash
nyxid channel-event channel create --conversation-id <name> --agent-key-id <id>
nyxid channel-event channel list [--org <id|slug|name>]
nyxid channel-event channel delete <id> [--yes]
```

## openclaw

One-shot interactive setup that connects a self-hosted OpenClaw gateway as a NyxID service.

```bash
nyxid openclaw setup [--url <gateway-url>] [--token-env <ENV>]
```

(For the node-agent side — running OpenClaw behind a credential node — use `nyxid node openclaw`.)

## telemetry

Edit the persisted anonymous-telemetry consent flag on this machine.

```bash
nyxid telemetry status     # resolved state + its source
nyxid telemetry enable     # opt in
nyxid telemetry disable    # opt out and clear the local anon ID
```

## pairing

Resume a `--no-wait` remote pairing started by a secret-issuing command and print its result.

```bash
nyxid pairing resume <PAIRING_ID>
```

## admin

Platform administration — requires the `admin` role.

```bash
nyxid admin invite-code create [--max-uses <n>] [--note <text>]
nyxid admin invite-code list
nyxid admin invite-code deactivate <id>
nyxid admin user list [--search <q>] [--page <n>] [--per-page <n>]
nyxid admin user show <id>
nyxid admin user set-role <id> --role admin|operator|user
```

## info & repo

```bash
nyxid info                 # CLI version + project links
nyxid repo [--open]        # print (or open) the project repository URL
```
