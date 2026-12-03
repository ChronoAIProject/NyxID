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
