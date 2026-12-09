# Local builds with GitHub-managed credentials

NyxID's `Local mobile release` workflow stores signing and store credentials in
this repository's Actions secrets. It runs the installed `mobile-release-runner`
on the dedicated Mac through the `nyxid-mobile-release` organisation runner group.
Xcode, Gradle, signing and artifact verification execute locally. GitHub holds
the workflow and encrypted secrets; the Mac receives protected working copies
for the queued job. TestFlight and Play internal testing are the supported
delivery destinations. Production submission is outside this workflow.

The runner implementation and lifecycle contract live in its separate source
repository's `GITHUB-CI.md`. The template
`github/nyxid-mobile-local-release.yml` and this repository's
`.github/workflows/mobile-local-release.yml` have the same contents.

## Configure repository secrets

Open [NyxID Actions secrets](https://github.com/ChronoAIProject/NyxID/settings/secrets/actions).
Use **New repository secret** for each required value:

| Platform | Name | Contents |
| --- | --- | --- |
| iOS | `IOS_DISTRIBUTION_P12_BASE64` | Base64 of the Apple Distribution certificate and private key exported as `.p12` |
| iOS | `IOS_DISTRIBUTION_P12_PASSWORD` | The `.p12` export password |
| iOS | `IOS_PROVISIONING_PROFILES_BASE64_JSON` | JSON array of base64 App Store profiles for the main app and Watch app |
| iOS | `APP_STORE_CONNECT_API_KEY_P8` | PEM contents of the existing Apple API `.p8` |
| iOS | `APP_STORE_CONNECT_KEY_ID` | Apple API Key ID; a repository variable also works |
| iOS | `APP_STORE_CONNECT_ISSUER_ID` | Apple API Issuer ID; a repository variable also works |
| Android | `ANDROID_UPLOAD_KEYSTORE_BASE64` | Base64 of the existing Android upload keystore |
| Android | `ANDROID_KEYSTORE_PASSWORD` | Keystore password |
| Android | `ANDROID_KEY_ALIAS` | Existing upload-key alias |
| Android | `ANDROID_KEY_PASSWORD` | Upload-key password |
| Android delivery | `GOOGLE_PLAY_SERVICE_ACCOUNT_JSON` | Existing Play uploader service-account JSON |
| Optional | `MOBILE_BUILD_ENV_JSON` | JSON object of additional string build-environment values |

Binary values use single-line base64. Each secret must fit GitHub's 48 KB limit.
Stream encoded files into `gh secret set` without printing them or pasting them
into chat. The runner setup guide contains the encoding commands. An Apple
API `.p8` authenticates provisioning/upload calls; iOS signing also requires the
distribution identity's private key. Retain existing registered upload keys.
Signing-only secrets are supplied only to `build` and `release`. Upload and
recovery actions receive only the platform's store API credentials; they reuse
the existing signed artifact and create no signing keychain.

## Mac runner access

NyxID is public. The Mac belongs to an organisation runner group restricted to
this repository and exactly:

```text
ChronoAIProject/NyxID/.github/workflows/mobile-local-release.yml@refs/heads/dev
```

The group uses selected-repository access, public-repository access enabled,
`restricted_to_workflows=true`, and the single workflow above. Ordinary PR
checks use hosted runners and cannot select this group from another workflow
or branch. Group configuration requires an organisation runner administrator.
No branch-protection or ruleset changes are required.

The Mac runs both its GitHub Actions service and the durable mobile worker
under its build user. After installation, group verification and secret setup,
set repository variable `MOBILE_LOCAL_RELEASE_ENABLED=true`. Keep it unset
until those prerequisites pass; the release job is gated by that value.

## Start a job

Open Actions → Local mobile release → Run workflow, choose **dev**, then set:

- `platform`: `ios` or `android`.
- `action`: `build` for a verified signed artifact, `release` to build and send
  it to TestFlight or Play internal testing, or a recovery action for an existing
  local job.
- `version` and `build`: explicit numbers for build/release; no automatic bump.
- `source_commit`: an exact SHA already merged into dev, or empty for the
  workflow's commit. Unmerged PR and fork commits are rejected.
- `build_job`: empty for build/release; the previous local job ID for `upload`,
  TestFlight `distribute`, or Play `commit` recovery.

The Actions log and step summary identify the local queue job. Signed artifacts
and receipts remain in that job's private directory on the Mac. A green build
proves local artifact verification; store acceptance and tester availability
are separate receipt states.

The detached worker owns credential lifetime and cleanup. Cancellation asks it
to stop the existing job. Restart recovery waits for any old child to exit,
preserves the upload barrier and then cleans temporary keys. Inspect that same
job and receipts before a new release attempt. Rerunning a GitHub run observes
the existing local job; it does not bypass upload reservations. Supply fresh
credentials through a new workflow for an explicitly selected recovery action.

## iOS build test notes

Every iOS build has a durable `build-test-notes.md` beside its local job or
release artifacts. The release operator creates it when freezing the source,
updates it as checks finish, and links it from the handoff and release/PR notes.
Build-only and TestFlight jobs use the same record. A build or upload receipt
does not establish functional acceptance; an authorized test build can supply
the artifact needed to complete signed-device checks.

The record identifies the marketing version/build, destination, queue job,
exact source SHA and any staged changes, IPA SHA-256, signing identity and
device/iOS version used. Before an IPA exists, its artifact/device fields are
explicitly pending. Establish the previous distributed build from a store or
runner receipt, recording whether that evidence represents TestFlight or a
public App Store release. Inventory all mobile and shared changes since that
artifact, including local configuration changes, linked PRs and required
backend/frontend dependencies. Missing source, configuration or receipt
evidence remains an identified gap. Unmerged work is listed separately.

Record the resolved nonsecret build profile: configured API/frontend/login
origins, both embedded domain sets, effective login trust and signed native
association hosts. Do not infer those values from the branch, a production
flag or example configuration. For each production and staging smoke row,
record the actual serving frontend/backend revisions, tested mobile artifact
or parser revision, fixture alias, method, UTC window, expected/observed result
and evidence path. Staging approval from the production app also records the
ChronoAI membership/flag gate, separate staging account ID and email, ephemeral
browser sign-in/MFA, approval and denial, unchanged production session, and
flag-enabled non-member refusal defined in the
[staging QR contract](../../docs/DEVICE_LOGIN_PROTOCOL.md#production-ios-approvals-for-staging).

| Required coverage for each build | Acceptance evidence |
| --- | --- |
| Production and staging QR login | Apply the [app-link release requirements and device matrix](APP_LINKS.md#release-compatibility-requirements) to both environments. Distinguish rendered-QR decoding/installed-parser trust, public preview/manual entry, authenticated approval/denial, original-browser session collection, expiry/regeneration and signed-device cold/running handoff. Parser or preview success alone is partial. |
| Account/session behavior | Sign-in, restore/refresh, foreground/network recovery and logout retain the current person's session and request ownership. Record real-device or simulated/mocked coverage accurately. |
| Usage & credits | Follow the [native billing contract](RN_WEB_PARITY.md#native-ui-alignment-after-main-integration): readiness, real balance, disabled/unavailable states, recovery and independent grants/allowances/history. A login fixture with billing disabled supplies no live billing acceptance. |
| Plugins/services | Discovery, existing connector health and native setup/navigation preserve the selected account and scope. Exercise setup mutations only with an authorized owned fixture. |
| Chat | Sending, streamed Markdown, completion and persisted history remain usable without duplicate sends or replies. Identify actual chat/backend execution separately from renderer/component tests. |
| Other changed native/shared features | Add focused smoke rows for affected features and dependencies, including push/Watch/custom-scheme routing when changed. Record relevant regression-suite, type/lint, native-sync and CI results at their exact revisions. |

Each row uses `PASS`, `FAIL`, `BLOCKED`, `NOT_RUN` or `NOT_APPLICABLE`, with a
reason for every non-pass. A pass requires an observed expected result; source
ancestry, a green build, an association file or a successful upload is not a
substitute. Keep unit/component, live local, deployed-environment and physical
signed-device results separate. Prior evidence retains its original revision;
reuse requires an explicit equivalence assessment and its limits. A changed
runtime, resolved profile or signed artifact requires the affected checks again.

Any failed or unexecuted required functional row leaves acceptance incomplete.
Continue authorized build/upload work needed to obtain a testable artifact,
while reporting technical build/upload success separately from product
acceptance. Record the blocker, owner and next check. Production/staging still
serving an earlier revision remains deployment acceptance pending, even when
the candidate passes locally. Do not replace a failure with a prediction that
the next release works. Preserve failed attempts and resource cleanup evidence.

Use this structure for each build, expanding the matrix above into individual
production/staging and physical-device cases:

```markdown
# iOS build test notes: VERSION (BUILD)

- Source/ref and staged changes:
- Previous distributed build/source and receipt type:
- Mobile/shared/config changes and required companion PRs:
- Queue job / destination / IPA SHA-256:
- Resolved nonsecret origins/trust / signed associations:
- Test device/iOS version / fixture aliases:

| Case / environment | Mobile + web/API revisions | Method | Expected / observed | Status | UTC / evidence / blocker owner and next action |
| --- | --- | --- | --- | --- | --- |
| Production QR parser / public preview | Pending | Pending | Pending | NOT_RUN | Pending |
| Production QR approval / browser session | Pending | Pending | Pending | NOT_RUN | Pending |
| Staging QR parser / public preview | Pending | Pending | Pending | NOT_RUN | Pending |
| Staging QR approval / browser session | Pending | Pending | Pending | NOT_RUN | Pending |
| Signed-device camera / cold-running handoff | Pending | Pending | Pending | NOT_RUN | Pending |
| Sessions / billing / plugins / chat (separate rows per case) | Pending | Pending | Pending | NOT_RUN | Pending |

- Artifact verification / upload receipt / store processing:
- Functional acceptance and outstanding gates:
- Cleanup and retained evidence:
```

Keep credentials, cookies, tokens, private polling material and full private
environment files out of test notes, PRs and tester-facing release notes. Use
nonsecret fixture aliases and redact QR/public request codes in shared evidence
when they are unnecessary to establish the result. Tester-facing notes describe
the included fixes and checks the tester needs to perform; this record holds
the technical evidence and unresolved acceptance conditions.
